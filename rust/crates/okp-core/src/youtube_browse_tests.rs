use super::*;

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

pub(crate) const NOW: u64 = 1_766_000_000;
const CH_A: &str = "UC_x5XG1OV2P6uZZ5FSM9Ttw";
const CH_B: &str = "UCBR8-60-B28hp2BmDPdntcQ";

pub(crate) fn legacy_subscriptions_reply() -> Value {
    json!({
        "responseContext": {"visitorData": "CgtWaXNpdG9yMTIz"},
        "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {"content": {
            "richGridRenderer": {"contents": [
                {"richItemRenderer": {"content": {"videoRenderer": {
                    "videoId": "vidLegacy01",
                    "title": {"runs": [{"text": "Kernel scheduling "}, {"text": "deep dive"}]},
                    "ownerText": {"runs": [{"text": "Dev Channel", "navigationEndpoint": {"browseEndpoint": {"browseId": CH_A}}}]},
                    "thumbnail": {"thumbnails": [{"url": "https://i.ytimg.com/vi/vidLegacy01/default.jpg"}, {"url": "https://i.ytimg.com/vi/vidLegacy01/hq720.jpg"}]},
                    "publishedTimeText": {"simpleText": "3 days ago"},
                    "lengthText": {"simpleText": "41:07"},
                    "viewCountText": {"simpleText": "12,345 views"},
                    "descriptionSnippet": {"runs": [{"text": "How CFS became EEVDF"}]},
                    "thumbnailOverlays": [
                        {"thumbnailOverlayResumePlaybackRenderer": {"percentDurationWatched": 100}},
                        {"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "41:07"}, "style": "DEFAULT"}}
                    ]
                }}}},
                {"richItemRenderer": {"content": {"videoRenderer": {
                    "videoId": "vidShort001",
                    "title": {"simpleText": "One trick"},
                    "shortBylineText": {"runs": [{"text": "Dev Channel", "navigationEndpoint": {"browseEndpoint": {"browseId": CH_A}}}]},
                    "navigationEndpoint": {"commandMetadata": {"webCommandMetadata": {"url": "/shorts/vidShort001"}}, "reelWatchEndpoint": {"videoId": "vidShort001"}},
                    "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "SHORTS"}, "style": "SHORTS"}}]
                }}}},
                {"richItemRenderer": {"content": {"videoRenderer": {
                    "videoId": "vidLive0001",
                    "title": {"simpleText": "Morning news live"},
                    "longBylineText": {"runs": [{"text": "News Desk", "navigationEndpoint": {"browseEndpoint": {"browseId": CH_B}}}]},
                    "viewCountText": {"runs": [{"text": "1,234"}, {"text": " watching"}]},
                    "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_LIVE_NOW", "label": "LIVE"}}]
                }}}},
                {"richItemRenderer": {"content": {"videoRenderer": {
                    "videoId": "vidPremier1",
                    "title": {"simpleText": "Album premiere"},
                    "ownerText": {"runs": [{"text": "News Desk", "navigationEndpoint": {"browseEndpoint": {"browseId": CH_B}}}]},
                    "upcomingEventData": {"startTime": "1766100000"},
                    "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "UPCOMING"}, "style": "UPCOMING"}}]
                }}}},
                {"richItemRenderer": {"content": {"gridVideoRenderer": {
                    "videoId": "vidMember01",
                    "title": {"simpleText": "Members Q&A"},
                    "shortBylineText": {"runs": [{"text": "Dev Channel", "navigationEndpoint": {"browseEndpoint": {"browseId": CH_A}}}]},
                    "publishedTimeText": {"simpleText": "Streamed 2 weeks ago"},
                    "badges": [{"metadataBadgeRenderer": {"style": "BADGE_STYLE_TYPE_MEMBERS_ONLY", "label": "Members only"}}],
                    "thumbnailOverlays": [{"thumbnailOverlayTimeStatusRenderer": {"text": {"simpleText": "1:02:03"}, "style": "DEFAULT"}}]
                }}}},
                {"richItemRenderer": {"content": {"adSlotRenderer": {"unknown": true}}}},
                {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "4qmFsgLegacyNext", "request": "CONTINUATION_REQUEST_TYPE_BROWSE"}}}}
            ]}
        }}}]}}
    })
}

fn lockup_continuation_reply() -> Value {
    json!({
        "responseContext": {"mainAppWebResponseContext": {"loggedOut": false}},
        "onResponseReceivedActions": [{"appendContinuationItemsAction": {"continuationItems": [
            {"richItemRenderer": {"content": {"lockupViewModel": {
                "contentId": "vidLockup01",
                "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "contentImage": {"thumbnailViewModel": {
                    "image": {"sources": [{"url": "https://i.ytimg.com/vi/vidLockup01/hqdefault.jpg", "width": 480}]},
                    "overlays": [
                        {"thumbnailOverlayBadgeViewModel": {"thumbnailBadges": [{"thumbnailBadgeViewModel": {"text": "8:20", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"}}]}},
                        {"thumbnailBottomOverlayViewModel": {"progressBar": {"thumbnailOverlayProgressBarViewModel": {"startPercent": 40}}}}
                    ]
                }},
                "metadata": {"lockupMetadataViewModel": {
                    "title": {"content": "Rust 2027 edition preview"},
                    "metadata": {"contentMetadataViewModel": {"metadataRows": [
                        {"metadataParts": [{"text": {"content": "Dev Channel", "commandRuns": [{"onTap": {"innertubeCommand": {"browseEndpoint": {"browseId": CH_A}}}}]}}]},
                        {"metadataParts": [{"text": {"content": "48K views"}}, {"text": {"content": "5 hours ago"}}]}
                    ]}}
                }},
                "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"commandMetadata": {"webCommandMetadata": {"url": "/watch?v=vidLockup01"}}, "watchEndpoint": {"videoId": "vidLockup01"}}}}}
            }}}},
            {"richItemRenderer": {"content": {"lockupViewModel": {
                "contentId": "vidLockLive",
                "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "contentImage": {"thumbnailViewModel": {
                    "image": {"sources": [{"url": "https://i.ytimg.com/vi/vidLockLive/hqdefault.jpg"}]},
                    "overlays": [{"thumbnailOverlayBadgeViewModel": {"thumbnailBadges": [{"thumbnailBadgeViewModel": {"text": "LIVE", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_LIVE"}}]}}]
                }},
                "metadata": {"lockupMetadataViewModel": {
                    "title": {"content": "Markets open"},
                    "metadata": {"contentMetadataViewModel": {"metadataRows": [
                        {"metadataParts": [{"text": {"content": "News Desk", "commandRuns": [{"onTap": {"innertubeCommand": {"browseEndpoint": {"browseId": CH_B}}}}]}}],
                         "badges": [{"badgeViewModel": {"badgeText": "Members only", "badgeStyle": "BADGE_MEMBERS_ONLY"}}]},
                        {"metadataParts": [{"text": {"content": "900 watching"}}]}
                    ]}}
                }}
            }}}},
            {"richItemRenderer": {"content": {"lockupViewModel": {
                "contentId": "PLplaylist000000000000000000000000",
                "contentType": "LOCKUP_CONTENT_TYPE_PLAYLIST",
                "metadata": {"lockupMetadataViewModel": {"title": {"content": "A playlist"}}}
            }}}},
            {"richItemRenderer": {"content": {"lockupViewModel": {
                "contentId": "vidShortLk1",
                "contentType": "LOCKUP_CONTENT_TYPE_SHORT",
                "metadata": {"lockupMetadataViewModel": {"title": {"content": "Short as lockup"}}}
            }}}},
            {"richSectionRenderer": {"content": {"richShelfRenderer": {"contents": [
                {"richItemRenderer": {"content": {"shortsLockupViewModel": {
                    "entityId": "shorts-shelf-item-vidShortVM1",
                    "onTap": {"innertubeCommand": {"commandMetadata": {"webCommandMetadata": {"url": "/shorts/vidShortVM1"}}, "reelWatchEndpoint": {"videoId": "vidShortVM1"}}},
                    "overlayMetadata": {"primaryText": {"content": "Sixty seconds of Rust"}, "secondaryText": {"content": "1.2M views"}},
                    "thumbnail": {"sources": [{"url": "https://i.ytimg.com/vi/vidShortVM1/frame0.jpg"}]}
                }}}}
            ]}}}},
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "4qmFsgLockupNext"}}}}
        ]}}]
    })
}

pub(crate) fn search_reply() -> Value {
    json!({
        "contents": {"twoColumnSearchResultsRenderer": {"primaryContents": {"sectionListRenderer": {"contents": [
            {"itemSectionRenderer": {"contents": [
                {"channelRenderer": {
                    "channelId": CH_A,
                    "title": {"simpleText": "Dev Channel"},
                    "navigationEndpoint": {"browseEndpoint": {"browseId": CH_A, "canonicalBaseUrl": "/@devchannel"}},
                    "thumbnail": {"thumbnails": [{"url": "//yt3.ggpht.com/avatar=s88"}]}
                }},
                {"videoRenderer": {
                    "videoId": "vidSearch01",
                    "title": {"runs": [{"text": "Homelab tour"}]},
                    "ownerText": {"runs": [{"text": "Dev Channel", "navigationEndpoint": {"browseEndpoint": {"browseId": CH_A}}}]},
                    "lengthText": {"simpleText": "12:00"},
                    "publishedTimeText": {"simpleText": "1 year ago"},
                    "detailedMetadataSnippets": [{"snippetText": {"runs": [{"text": "Proxmox and "}, {"text": "ZFS"}]}}]
                }}
            ]}},
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "EpMDEgxob21lbGFi"}}}}
        ]}}}}
    })
}

fn by_id<'a>(feed: &'a [FeedVideo], id: &str) -> &'a FeedVideo {
    feed.iter()
        .find(|video| video.video_id == id)
        .unwrap_or_else(|| panic!("{id} missing from {feed:?}"))
}

#[test]
fn legacy_video_renderer_feed_parses_status_badges_progress_and_continuation() {
    let feed = parse_browse_reply(&legacy_subscriptions_reply(), NOW);
    let ids: Vec<&str> = feed.videos.iter().map(|v| v.video_id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "vidLegacy01",
            "vidShort001",
            "vidLive0001",
            "vidPremier1",
            "vidMember01"
        ]
    );
    assert_eq!(feed.continuation.as_deref(), Some("4qmFsgLegacyNext"));
    assert_eq!(feed.visitor_data.as_deref(), Some("CgtWaXNpdG9yMTIz"));
    assert!(!feed.logged_out);

    let regular = by_id(&feed.videos, "vidLegacy01");
    assert_eq!(regular.title, "Kernel scheduling deep dive");
    assert_eq!(regular.channel_id.as_deref(), Some(CH_A));
    assert_eq!(regular.channel_name.as_deref(), Some("Dev Channel"));
    assert_eq!(
        regular.thumbnail_url.as_deref(),
        Some("https://i.ytimg.com/vi/vidLegacy01/hq720.jpg")
    );
    assert_eq!(regular.duration_seconds, Some(41 * 60 + 7));
    assert_eq!(regular.yt_watched_percent, Some(100));
    assert_eq!(regular.published_text.as_deref(), Some("3 days ago"));
    assert_eq!(
        regular.published_unix_estimate,
        Some(NOW as i64 - 3 * 86_400)
    );
    assert_eq!(
        regular.description_snippet.as_deref(),
        Some("How CFS became EEVDF")
    );
    assert!(!regular.is_short && !regular.is_live && !regular.is_upcoming_premiere);

    assert!(by_id(&feed.videos, "vidShort001").is_short);
    let live = by_id(&feed.videos, "vidLive0001");
    assert!(live.is_live);
    assert_eq!(live.channel_id.as_deref(), Some(CH_B));
    assert!(by_id(&feed.videos, "vidPremier1").is_upcoming_premiere);
    let members = by_id(&feed.videos, "vidMember01");
    assert!(members.is_members_only);
    assert_eq!(members.duration_seconds, Some(3723));
    assert_eq!(
        members.published_unix_estimate,
        Some(NOW as i64 - 14 * 86_400)
    );
}

#[test]
fn lockup_view_models_parse_duration_progress_live_members_and_shorts() {
    let feed = parse_browse_reply(&lockup_continuation_reply(), NOW);
    let ids: Vec<&str> = feed.videos.iter().map(|v| v.video_id.as_str()).collect();
    // The playlist lockup is not a video and must be skipped.
    assert_eq!(
        ids,
        ["vidLockup01", "vidLockLive", "vidShortLk1", "vidShortVM1"]
    );
    assert_eq!(feed.continuation.as_deref(), Some("4qmFsgLockupNext"));

    let video = by_id(&feed.videos, "vidLockup01");
    assert_eq!(video.title, "Rust 2027 edition preview");
    assert_eq!(video.channel_id.as_deref(), Some(CH_A));
    assert_eq!(video.channel_name.as_deref(), Some("Dev Channel"));
    assert_eq!(video.duration_seconds, Some(500));
    assert_eq!(video.yt_watched_percent, Some(40));
    assert_eq!(video.view_count_text.as_deref(), Some("48K views"));
    assert_eq!(video.published_unix_estimate, Some(NOW as i64 - 5 * 3_600));
    assert!(!video.is_short && !video.is_live);

    let live = by_id(&feed.videos, "vidLockLive");
    assert!(live.is_live);
    assert!(live.is_members_only);
    assert_eq!(live.channel_name.as_deref(), Some("News Desk"));
    assert_eq!(live.duration_seconds, None);

    assert!(by_id(&feed.videos, "vidShortLk1").is_short);
    let short = by_id(&feed.videos, "vidShortVM1");
    assert!(short.is_short);
    assert_eq!(short.title, "Sixty seconds of Rust");
    assert_eq!(short.view_count_text.as_deref(), Some("1.2M views"));
}

#[test]
fn search_reply_yields_channels_videos_and_snippets() {
    let feed = parse_browse_reply(&search_reply(), NOW);
    assert_eq!(feed.channels.len(), 1);
    assert_eq!(feed.channels[0].channel_id, CH_A);
    assert_eq!(feed.channels[0].handle.as_deref(), Some("@devchannel"));
    assert_eq!(
        feed.channels[0].thumbnail_url.as_deref(),
        Some("https://yt3.ggpht.com/avatar=s88")
    );
    let video = by_id(&feed.videos, "vidSearch01");
    assert_eq!(
        video.description_snippet.as_deref(),
        Some("Proxmox and ZFS")
    );
    assert_eq!(
        video.published_unix_estimate,
        Some(NOW as i64 - 365 * 86_400)
    );
    assert_eq!(feed.continuation.as_deref(), Some("EpMDEgxob21lbGFi"));
}

#[test]
fn parser_skips_malformed_cards_and_stops_at_depth_limit() {
    let mut deep =
        json!({"videoRenderer": {"videoId": "vidTooDeep1", "title": {"simpleText": "deep"}}});
    for _ in 0..(MAX_WALK_DEPTH + 8) {
        deep = json!({"wrapper": [deep]});
    }
    let reply = json!({
        "contents": [
            {"videoRenderer": {"videoId": "short", "title": {"simpleText": "bad id"}}},
            {"videoRenderer": {"videoId": "vidNoTitle1"}},
            {"lockupViewModel": {"contentId": "vidNoMeta01"}},
            {"futureRenderer": {"videoRenderer": {"videoId": "vidNested01", "title": {"simpleText": "nested ok"}}}},
            {"videoRenderer": {"videoId": "vidNested01", "title": {"simpleText": "duplicate"}}},
            deep
        ]
    });
    let feed = parse_browse_reply(&reply, NOW);
    let ids: Vec<&str> = feed.videos.iter().map(|v| v.video_id.as_str()).collect();
    assert_eq!(ids, ["vidNested01"]);
    assert_eq!(feed.videos[0].title, "nested ok");
}

#[test]
fn duration_and_relative_age_texts_parse_strictly() {
    assert_eq!(parse_duration_text("12:34"), Some(754));
    assert_eq!(parse_duration_text("1:02:03"), Some(3723));
    assert_eq!(parse_duration_text("0:59"), Some(59));
    assert_eq!(parse_duration_text("1:2"), None);
    assert_eq!(parse_duration_text("1:60"), None);
    assert_eq!(parse_duration_text("LIVE"), None);
    assert_eq!(parse_relative_age("Streamed 1 hour ago"), Some(3_600));
    assert_eq!(parse_relative_age("2 months ago"), Some(60 * 86_400));
    assert_eq!(parse_relative_age("Scheduled for 12/25/26"), None);
}

// ---- loopback HTTP ---------------------------------------------------------

pub(crate) struct Captured {
    pub(crate) target: String,
    pub(crate) headers: String,
    pub(crate) body: Value,
}

pub(crate) struct Server {
    pub(crate) origin: String,
    requests: Arc<Mutex<Vec<Captured>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl Server {
    pub(crate) fn start(replies: Vec<String>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (requests_srv, stop_srv) = (Arc::clone(&requests), Arc::clone(&stop));
        let handle = thread::spawn(move || {
            let mut replies = replies.into_iter();
            while !stop_srv.load(Ordering::Acquire) {
                let mut sock = match listener.accept() {
                    Ok((sock, _)) => sock,
                    Err(err) if err.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(1));
                        continue;
                    }
                    Err(_) => break,
                };
                sock.set_nonblocking(false).unwrap();
                let mut reader = BufReader::new(sock.try_clone().unwrap());
                let mut first = String::new();
                reader.read_line(&mut first).unwrap();
                let mut headers = String::new();
                let mut length = 0usize;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    let lower = line.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap();
                    }
                    headers.push_str(&lower);
                }
                let mut body = vec![0u8; length];
                reader.read_exact(&mut body).unwrap();
                requests_srv.lock().unwrap().push(Captured {
                    target: first.split_whitespace().nth(1).unwrap_or("").to_owned(),
                    headers,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                });
                let reply = replies.next().unwrap_or_else(|| http(500, &[], "{}"));
                sock.write_all(reply.as_bytes()).unwrap();
            }
        });
        Self {
            origin,
            requests,
            stop,
            handle: Some(handle),
        }
    }

    pub(crate) fn finish(mut self) -> Vec<Captured> {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            handle.join().unwrap();
        }
        std::mem::take(&mut *self.requests.lock().unwrap())
    }
}

pub(crate) fn http(status: u16, extra: &[&str], body: &str) -> String {
    let mut reply = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for header in extra {
        reply.push_str(header);
        reply.push_str("\r\n");
    }
    reply.push_str("\r\n");
    reply.push_str(body);
    reply
}

fn cookie(domain: &str, name: &str, value: &str) -> WebCookie {
    WebCookie {
        name: name.to_owned(),
        value: value.to_owned(),
        domain: domain.to_owned(),
        path: "/".to_owned(),
        secure: true,
        http_only: true,
        expires: Some(1_900_000_000),
    }
}

pub(crate) fn signed_jar() -> Vec<WebCookie> {
    vec![
        cookie(".youtube.com", "LOGIN_INFO", "login"),
        cookie(".youtube.com", "SAPISID", "sapisid"),
        cookie(".youtube.com", "__Secure-3PAPISID", "p3"),
        cookie(".google.com", "SID", "google-only"),
    ]
}

#[test]
fn signed_subscriptions_send_web_headers_and_return_rotations_and_continuation() {
    let server = Server::start(vec![
        http(
            200,
            &[
                "Set-Cookie: __Secure-3PSIDTS=rotated; Domain=.youtube.com; Path=/; Max-Age=3600; Secure; HttpOnly",
            ],
            &legacy_subscriptions_reply().to_string(),
        ),
        http(200, &[], &lockup_continuation_reply().to_string()),
    ]);
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW)
        .with_account(1, Some("117000000000000000000".to_owned()));
    let jar = signed_jar();
    let first = client
        .fetch_subscriptions(BrowseIdentity::Account(&jar), None)
        .unwrap();
    assert!(first.signed);
    assert_eq!(first.videos.len(), 5);
    assert_eq!(first.continuation.as_deref(), Some("4qmFsgLegacyNext"));
    assert_eq!(first.rotated_cookies.len(), 1);
    assert_eq!(first.rotated_cookies[0].name, "__Secure-3PSIDTS");
    assert_eq!(first.rotated_cookies[0].expires, Some(NOW as i64 + 3600));

    let second = client
        .fetch_subscriptions(BrowseIdentity::Account(&jar), first.continuation.as_deref())
        .unwrap();
    assert_eq!(second.videos.len(), 4);
    assert_eq!(second.continuation.as_deref(), Some("4qmFsgLockupNext"));

    let requests = server.finish();
    assert_eq!(requests.len(), 2);
    let req = &requests[0];
    assert_eq!(req.target, "/youtubei/v1/browse?prettyPrint=false");
    assert!(
        req.headers.contains("x-youtube-client-name: 1\r\n"),
        "{}",
        req.headers
    );
    assert!(req.headers.contains(&format!(
        "x-youtube-client-version: {WEB_CLIENT_VERSION}\r\n"
    )));
    assert!(req.headers.contains("origin: https://www.youtube.com\r\n"));
    assert!(
        req.headers
            .contains("x-origin: https://www.youtube.com\r\n")
    );
    assert!(req.headers.contains("x-goog-authuser: 1\r\n"));
    assert!(
        req.headers
            .contains("x-goog-pageid: 117000000000000000000\r\n")
    );
    assert!(
        req.headers
            .contains("authorization: sapisidhash 1766000000_")
    );
    assert!(
        req.headers
            .contains("cookie: login_info=login; sapisid=sapisid; __secure-3papisid=p3\r\n")
    );
    assert!(!req.headers.contains("google-only"));
    assert_eq!(req.body["browseId"], "FEsubscriptions");
    assert_eq!(req.body["context"]["client"]["clientName"], "WEB");
    assert_eq!(requests[1].body["continuation"], "4qmFsgLegacyNext");
    assert!(requests[1].body.get("browseId").is_none());
}

#[test]
fn private_session_and_stale_cookies_never_reach_the_network_for_account_feeds() {
    let server = Server::start(Vec::new());
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW);
    let jar = signed_jar();
    // Stale rotation: LOGIN_INFO cleared, 3P APISID left behind.
    let stale = vec![cookie(".youtube.com", "__Secure-3PAPISID", "p3")];

    assert_eq!(
        client.fetch_subscriptions(BrowseIdentity::PrivateSession, None),
        Err(BrowseError::PrivateSession)
    );
    assert_eq!(
        client.fetch_channels(BrowseIdentity::PrivateSession, None),
        Err(BrowseError::PrivateSession)
    );
    assert_eq!(
        client.fetch_subscriptions(BrowseIdentity::SignedOut, None),
        Err(BrowseError::SignInRequired)
    );
    assert_eq!(
        client.fetch_subscriptions(BrowseIdentity::Account(&stale), None),
        Err(BrowseError::SignInRequired)
    );
    assert_eq!(
        client.fetch_channel_videos(BrowseIdentity::Account(&jar), "not-a-channel", None, None),
        Err(BrowseError::InvalidRequest("channel_id"))
    );
    assert_eq!(
        client.search_youtube(BrowseIdentity::Account(&jar), "   ", None),
        Err(BrowseError::InvalidRequest("query"))
    );
    assert!(server.finish().is_empty());
}

#[test]
fn search_works_signed_out_and_in_private_without_account_material() {
    let reply = search_reply().to_string();
    let server = Server::start(vec![
        http(
            200,
            &["Set-Cookie: VISITOR_INFO1_LIVE=x; Domain=.youtube.com"],
            &reply,
        ),
        http(200, &[], &reply),
        http(200, &[], &reply),
    ]);
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW);
    let jar = signed_jar();
    let private = client
        .search_youtube(BrowseIdentity::PrivateSession, "homelab", None)
        .unwrap();
    assert!(!private.signed);
    assert!(private.rotated_cookies.is_empty());
    assert_eq!(private.channels.len(), 1);
    let signed_out = client
        .search_youtube(BrowseIdentity::SignedOut, "homelab", None)
        .unwrap();
    assert_eq!(signed_out.videos.len(), 1);
    let signed = client
        .search_youtube(BrowseIdentity::Account(&jar), "", Some("EpMDEgxob21lbGFi"))
        .unwrap();
    assert!(signed.signed);

    let requests = server.finish();
    assert_eq!(requests.len(), 3);
    for req in &requests[..2] {
        assert_eq!(req.target, "/youtubei/v1/search?prettyPrint=false");
        assert!(!req.headers.contains("cookie:"), "{}", req.headers);
        assert!(!req.headers.contains("authorization:"));
        assert!(!req.headers.contains("x-goog-authuser:"));
        assert_eq!(req.body["query"], "homelab");
    }
    assert!(requests[2].headers.contains("authorization: sapisidhash"));
    assert_eq!(requests[2].body["continuation"], "EpMDEgxob21lbGFi");
}

#[test]
fn expired_session_and_rate_limit_map_to_typed_errors() {
    let logged_out = json!({"responseContext": {"mainAppWebResponseContext": {"loggedOut": true}}});
    let server = Server::start(vec![
        http(
            401,
            &[
                "Set-Cookie: LOGIN_INFO=; Domain=.youtube.com; Path=/; Expires=Thu, 01-Jan-1970 00:00:10 GMT; Secure",
            ],
            r#"{"error":{"code":401,"status":"UNAUTHENTICATED"}}"#,
        ),
        http(200, &[], &logged_out.to_string()),
        http(429, &[], "{}"),
        http(200, &[], "not json"),
    ]);
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW);
    let jar = signed_jar();
    let Err(BrowseError::SessionExpired { rotated_cookies }) =
        client.fetch_subscriptions(BrowseIdentity::Account(&jar), None)
    else {
        panic!("401 must be a session expiry");
    };
    assert_eq!(rotated_cookies.len(), 1);
    assert_eq!(rotated_cookies[0].name, "LOGIN_INFO");
    assert_eq!(rotated_cookies[0].expires, Some(10));
    assert_eq!(
        client.fetch_channels(BrowseIdentity::Account(&jar), None),
        Err(BrowseError::SessionExpired {
            rotated_cookies: Vec::new()
        })
    );
    assert_eq!(
        client.fetch_subscriptions(BrowseIdentity::Account(&jar), None),
        Err(BrowseError::RateLimited)
    );
    assert_eq!(
        client.fetch_subscriptions(BrowseIdentity::Account(&jar), None),
        Err(BrowseError::InvalidReply)
    );
    let requests = server.finish();
    assert_eq!(requests[1].body["browseId"], "FEchannels");
}

#[test]
fn channel_videos_use_videos_tab_and_fill_channel_from_page_metadata() {
    let reply = json!({
        "metadata": {"channelMetadataRenderer": {"title": "Dev Channel", "externalId": CH_A}},
        "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {"content": {"richGridRenderer": {"contents": [
            {"richItemRenderer": {"content": {"lockupViewModel": {
                "contentId": "vidChannel1",
                "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "metadata": {"lockupMetadataViewModel": {
                    "title": {"content": "Upload without byline"},
                    "metadata": {"contentMetadataViewModel": {"metadataRows": [
                        {"metadataParts": [{"text": {"content": "3K views"}}, {"text": {"content": "2 days ago"}}]}
                    ]}}
                }}
            }}}}
        ]}}}}]}}
    });
    let server = Server::start(vec![http(200, &[], &reply.to_string())]);
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW);
    let page = client
        .fetch_channel_videos(BrowseIdentity::PrivateSession, CH_A, None, None)
        .unwrap();
    assert_eq!(page.title.as_deref(), Some("Dev Channel"));
    assert_eq!(page.videos[0].channel_id.as_deref(), Some(CH_A));
    assert_eq!(page.videos[0].channel_name.as_deref(), Some("Dev Channel"));
    assert_eq!(page.videos[0].view_count_text.as_deref(), Some("3K views"));
    let requests = server.finish();
    assert_eq!(requests[0].body["browseId"], CH_A);
    assert_eq!(requests[0].body["params"], CHANNEL_VIDEOS_PARAMS);
    assert!(!requests[0].headers.contains("cookie:"));
}

fn lockup(id: &str, title: &str, rows: Value, badges: Value) -> Value {
    json!({"richItemRenderer": {"content": {"lockupViewModel": {
        "contentId": id,
        "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
        "contentImage": {"thumbnailViewModel": {
            "image": {"sources": [{"url": format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")}]},
            "overlays": [{"thumbnailOverlayBadgeViewModel": {"thumbnailBadges": badges}}]
        }},
        "metadata": {"lockupMetadataViewModel": {
            "title": {"content": title},
            "metadata": {"contentMetadataViewModel": {"metadataRows": rows}}
        }}
    }}}})
}

fn linked(text: &str, channel: &str) -> Value {
    json!({"text": {"content": text, "commandRuns": [{"onTap": {"innertubeCommand": {"browseEndpoint": {"browseId": channel}}}}]}})
}

fn plain(text: &str) -> Value {
    json!({"text": {"content": text}})
}

#[test]
fn lockup_channel_names_that_read_like_counts_and_waiting_premieres_parse_cleanly() {
    let reply = json!({"contents": [
        lockup(
            "vidPovLink1",
            "Linked channel named like a count",
            json!([
                {"metadataParts": [linked("Point of View", CH_A)]},
                {"metadataParts": [plain("1.2K views"), plain("2 days ago")]}
            ]),
            json!([{"thumbnailBadgeViewModel": {"text": "12:00"}}]),
        ),
        lockup(
            "vidBirdTv01",
            "Unlinked channel named like a live count",
            json!([
                {"metadataParts": [plain("Bird Watching TV")]},
                {"metadataParts": [plain("No views"), plain("1 hour ago")]}
            ]),
            json!([]),
        ),
        // A channel's Videos tab: no byline, the premiere's first part is
        // the waiting count.
        lockup(
            "vidWaiting1",
            "Album premiere",
            json!([
                {"metadataParts": [plain("123 waiting"), plain("Premieres 12/25/26, 8:00 PM")]}
            ]),
            json!([{"thumbnailBadgeViewModel": {"text": "Soon", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_UPCOMING"}}]),
        ),
        lockup(
            "vidLiveNow1",
            "Stream",
            json!([
                {"metadataParts": [linked("The View", CH_B)]},
                {"metadataParts": [plain("900 watching")]}
            ]),
            json!([]),
        )
    ]});
    let feed = parse_browse_reply(&reply, NOW);
    assert_eq!(feed.videos.len(), 4);

    let pov = by_id(&feed.videos, "vidPovLink1");
    assert_eq!(pov.channel_name.as_deref(), Some("Point of View"));
    assert_eq!(pov.channel_id.as_deref(), Some(CH_A));
    assert_eq!(pov.view_count_text.as_deref(), Some("1.2K views"));
    assert_eq!(pov.duration_seconds, Some(720));

    let bird = by_id(&feed.videos, "vidBirdTv01");
    assert_eq!(bird.channel_name.as_deref(), Some("Bird Watching TV"));
    assert_eq!(bird.view_count_text.as_deref(), Some("No views"));
    assert!(!bird.is_live);

    let waiting = by_id(&feed.videos, "vidWaiting1");
    assert_eq!(
        waiting.channel_name, None,
        "a waiting count is not a byline"
    );
    assert_eq!(waiting.view_count_text.as_deref(), Some("123 waiting"));
    assert!(waiting.is_upcoming_premiere);
    assert!(
        !waiting.is_live,
        "a premiere that has not started is not live"
    );

    let live = by_id(&feed.videos, "vidLiveNow1");
    assert_eq!(live.channel_name.as_deref(), Some("The View"));
    assert!(live.is_live && !live.is_upcoming_premiere);
}

#[test]
fn upcoming_lockup_badge_style_marks_a_premiere() {
    let reply = json!({"contents": [lockup(
        "vidUpStyle1",
        "Launch event",
        json!([{"metadataParts": [linked("Dev Channel", CH_A)]}]),
        json!([{"thumbnailBadgeViewModel": {"text": "Dec 25", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_UPCOMING"}}]),
    )]});
    let feed = parse_browse_reply(&reply, NOW);
    assert!(by_id(&feed.videos, "vidUpStyle1").is_upcoming_premiere);
}

#[test]
fn shorts_lockup_reads_the_thumbnail_view_model_image() {
    let reply = json!({"contents": [{"shortsLockupViewModel": {
        "entityId": "shorts-shelf-item-vidShortTV1",
        "onTap": {"innertubeCommand": {"reelWatchEndpoint": {"videoId": "vidShortTV1"}}},
        "overlayMetadata": {"primaryText": {"content": "Quick tip"}},
        "thumbnailViewModel": {"thumbnailViewModel": {"image": {"sources": [
            {"url": "https://i.ytimg.com/vi/vidShortTV1/oardefault.jpg"}
        ]}}}
    }}]});
    let feed = parse_browse_reply(&reply, NOW);
    assert_eq!(
        by_id(&feed.videos, "vidShortTV1").thumbnail_url.as_deref(),
        Some("https://i.ytimg.com/vi/vidShortTV1/oardefault.jpg")
    );
}

#[test]
fn a_nested_shelf_continuation_never_becomes_the_feed_continuation() {
    let shelf = |token: &str| {
        json!({"richSectionRenderer": {"content": {"richShelfRenderer": {"contents": [
            {"richItemRenderer": {"content": {"videoRenderer": {"videoId": "vidInShelf1", "title": {"simpleText": "In a shelf"}}}}},
            {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": token}}}}
        ]}}}})
    };
    // Last page of a feed: only the shelf has a continuation.
    let last_page = json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {"continuationItems": [
        {"richItemRenderer": {"content": {"videoRenderer": {"videoId": "vidTopLevel", "title": {"simpleText": "Top"}}}}},
        shelf("4qmFsgShelfMore")
    ]}}]});
    let feed = parse_browse_reply(&last_page, NOW);
    assert_eq!(feed.videos.len(), 2, "shelf cards still count");
    assert_eq!(feed.continuation, None);

    // The feed's own continuation wins even when a shelf follows it.
    let middle_page = json!({"contents": [
        {"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": "4qmFsgFeedNext"}}}},
        {"reelShelfRenderer": {"items": [], "continuations": [{"nextContinuationData": {"continuation": "4qmFsgReelMore"}}]}},
        shelf("4qmFsgShelfMore")
    ]});
    let feed = parse_browse_reply(&middle_page, NOW);
    assert_eq!(feed.continuation.as_deref(), Some("4qmFsgFeedNext"));
}

#[test]
fn channel_videos_continuation_pages_keep_the_channel_name_the_caller_passes() {
    let reply = json!({
        "onResponseReceivedActions": [{"appendContinuationItemsAction": {"continuationItems": [
            {"richItemRenderer": {"content": {"lockupViewModel": {
                "contentId": "vidChannel2",
                "contentType": "LOCKUP_CONTENT_TYPE_VIDEO",
                "metadata": {"lockupMetadataViewModel": {
                    "title": {"content": "Page two upload"},
                    "metadata": {"contentMetadataViewModel": {"metadataRows": [
                        {"metadataParts": [{"text": {"content": "1K views"}}, {"text": {"content": "3 weeks ago"}}]}
                    ]}}
                }}
            }}}}
        ]}}]
    });
    let server = Server::start(vec![
        http(200, &[], &reply.to_string()),
        http(200, &[], &reply.to_string()),
    ]);
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW);
    let page = client
        .fetch_channel_videos(
            BrowseIdentity::PrivateSession,
            CH_A,
            Some("4qmFsgPage2"),
            Some(" Dev Channel "),
        )
        .unwrap();
    assert_eq!(page.title.as_deref(), Some("Dev Channel"));
    assert_eq!(page.videos[0].channel_id.as_deref(), Some(CH_A));
    assert_eq!(page.videos[0].channel_name.as_deref(), Some("Dev Channel"));
    let unnamed = client
        .fetch_channel_videos(
            BrowseIdentity::PrivateSession,
            CH_A,
            Some("4qmFsgPage2"),
            None,
        )
        .unwrap();
    assert_eq!(unnamed.videos[0].channel_name, None);
    let requests = server.finish();
    assert_eq!(requests[0].body["continuation"], "4qmFsgPage2");
}

#[test]
fn debug_output_of_errors_pages_and_identities_never_shows_cookie_values() {
    let rotated = vec![cookie(
        ".youtube.com",
        "__Secure-1PSIDTS",
        "sidts-secret-value",
    )];
    let error = BrowseError::SessionExpired {
        rotated_cookies: rotated.clone(),
    };
    let page = BrowsePage {
        signed: true,
        rotated_cookies: rotated.clone(),
        ..BrowsePage::default()
    };
    let jar = signed_jar();
    let texts = [
        format!("{error:?}"),
        format!("{:?}", Err::<BrowsePage, _>(error.clone())),
        format!("{page:?}"),
        format!("{:?}", BrowseIdentity::Account(&jar)),
        format!("{:#?}", BrowseIdentity::Account(&rotated)),
    ];
    for text in &texts {
        assert!(!text.contains("sidts-secret-value"), "{text}");
        for secret in jar.iter().map(|c| c.value.as_str()) {
            assert!(!text.contains(secret), "{text}");
        }
    }
    assert!(texts[0].contains("SessionExpired"));
    assert_eq!(error.to_string(), error.user_message());
    assert_eq!(
        BrowseError::RateLimited.to_string(),
        "YouTube asked us to slow down. Try again in a minute."
    );
    let boxed: Box<dyn std::error::Error> = Box::new(BrowseError::Network);
    assert_eq!(boxed.to_string(), "YouTube could not be reached.");
}

fn continuation_item(token: &str) -> Value {
    json!({"continuationItemRenderer": {"continuationEndpoint": {"continuationCommand": {"token": token}}}})
}

fn engagement_panel(token: &str) -> Value {
    json!({"engagementPanelSectionListRenderer": {"content": {"sectionListRenderer": {"contents": [
        {"itemSectionRenderer": {"contents": [continuation_item(token)]}}
    ]}}}})
}

// Sanitized from a live channel Videos tab (2026-12): the header's About and
// description panels carry their own continuations. Map keys are walked in
// sorted order, so `header` comes after `contents` and its panel token used
// to replace the uploads' token; paging on then returned the About card.
#[test]
fn a_channel_header_panel_continuation_never_replaces_the_uploads_continuation() {
    let open_panel = |token: &str| {
        json!({"rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {
            "showEngagementPanelEndpoint": {"engagementPanel": engagement_panel(token)}
        }}}}})
    };
    let reply = json!({
        "contents": {"twoColumnBrowseResultsRenderer": {"tabs": [{"tabRenderer": {"content": {"richGridRenderer": {"contents": [
            lockup(
                "vidChanUp01",
                "Upload",
                json!([{"metadataParts": [plain("9.9M views"), plain("9 days ago")]}]),
                json!([{"thumbnailBadgeViewModel": {"text": "12:34", "badgeStyle": "THUMBNAIL_OVERLAY_BADGE_STYLE_DEFAULT"}}]),
            ),
            continuation_item("4qmFsgUploadsNext")
        ]}}}}]}},
        "header": {"pageHeaderRenderer": {"pageTitle": "Dev Channel", "content": {"pageHeaderViewModel": {
            "attribution": {"attributionViewModel": open_panel("4qmFsgAttribution")},
            "description": {"descriptionPreviewViewModel": open_panel("4qmFsgAboutPanel")}
        }}}},
        "onResponseReceivedEndpoints": [engagement_panel("4qmFsgLoosePanel")]
    });
    let feed = parse_browse_reply(&reply, NOW);
    assert_eq!(feed.continuation.as_deref(), Some("4qmFsgUploadsNext"));
    assert_eq!(feed.title.as_deref(), Some("Dev Channel"));
    assert_eq!(feed.videos.len(), 1);
}

// Sanitized from a live subscriptions feed (2026-12): a collaboration's
// byline is not a channel link but opens a dialog that lists every channel.
#[test]
fn a_collaboration_lockup_takes_its_channel_from_the_byline_dialog() {
    let listed = |name: &str, channel: &str| {
        json!({"listItemViewModel": {
            "title": {"content": name},
            "rendererContext": {"commandContext": {"onTap": {"innertubeCommand": {"browseEndpoint": {"browseId": channel}}}}}
        }})
    };
    let byline = json!({"text": {
        "content": "Dev Channel and News Desk",
        "commandRuns": [{"onTap": {"innertubeCommand": {"showDialogCommand": {"panelLoadingStrategy": {"inlineContent": {
            "dialogViewModel": {"customContent": {"listViewModel": {"listItems": [
                listed("Dev Channel", CH_A),
                listed("News Desk", CH_B)
            ]}}}
        }}}}}}]
    }});
    let reply = json!({"contents": [lockup(
        "vidCollab01",
        "Joint stream recap",
        json!([
            {"metadataParts": [byline]},
            {"metadataParts": [plain("12K views"), plain("3 hours ago")]}
        ]),
        json!([{"thumbnailBadgeViewModel": {"text": "1:02:03"}}]),
    )]});
    let feed = parse_browse_reply(&reply, NOW);
    let video = by_id(&feed.videos, "vidCollab01");
    assert_eq!(video.channel_id.as_deref(), Some(CH_A));
    assert_eq!(
        video.channel_name.as_deref(),
        Some("Dev Channel and News Desk")
    );
    assert_eq!(video.view_count_text.as_deref(), Some("12K views"));
    assert_eq!(video.duration_seconds, Some(3723));
}

// Live channel Videos tabs (2026-12) answer page two and later with tokens of
// about 4,900 characters; a 4 KiB cap ended paging after the second page.
#[test]
fn long_channel_continuation_tokens_are_parsed_and_sent() {
    let long_token = format!("4qmFsgL{}", "x".repeat(4_933));
    assert_eq!(long_token.len(), 4_940);
    let reply = json!({"onResponseReceivedActions": [{"appendContinuationItemsAction": {"continuationItems": [
        lockup(
            "vidPage3001",
            "Third page upload",
            json!([{"metadataParts": [plain("2K views"), plain("1 month ago")]}]),
            json!([]),
        ),
        continuation_item(&long_token)
    ]}}]});
    let feed = parse_browse_reply(&reply, NOW);
    assert_eq!(feed.continuation.as_deref(), Some(long_token.as_str()));

    let server = Server::start(vec![http(200, &[], &reply.to_string())]);
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW);
    let page = client
        .fetch_channel_videos(
            BrowseIdentity::PrivateSession,
            CH_A,
            Some(&long_token),
            Some("Dev Channel"),
        )
        .unwrap();
    assert_eq!(page.continuation.as_deref(), Some(long_token.as_str()));
    let requests = server.finish();
    assert_eq!(requests[0].body["continuation"], long_token.as_str());

    let absurd = "x".repeat(16 * 1024 + 1);
    let reply = json!({"contents": [continuation_item(&absurd)]});
    assert_eq!(parse_browse_reply(&reply, NOW).continuation, None);
}

#[test]
fn the_active_channel_is_asked_of_youtube_only_and_with_its_own_cookies() {
    let settings = json!({"LOGGED_IN": true, "DELEGATED_SESSION_ID": "100000000000000000001"});
    let web_page = crate::youtube_channel::tests::web_page(&settings);
    let elsewhere = Server::start(vec![http(200, &[], &web_page)]);
    let moved = format!("Location: {}/", elsewhere.origin);
    let server = Server::start(vec![
        http(
            200,
            &["Set-Cookie: SIDCC=rotated; Domain=.youtube.com; Path=/; Secure"],
            &web_page,
        ),
        http(302, &[&moved], ""),
        http(200, &[], "<html>Sign in</html>"),
    ]);
    let rotated = Arc::new(Mutex::new(Vec::new()));
    let client = YoutubeBrowseClient::for_loopback_test(server.origin.clone(), NOW)
        .collecting_rotated(rotated.clone());
    let jar = signed_jar();
    let account = BrowseIdentity::Account(&jar);
    let as_channel = client.clone().with_account(1, Some("1000001".into()));
    assert!(!format!("{as_channel:?}").contains("1000001"));
    let channel = client.fetch_active_channel(account).unwrap();
    assert_eq!(channel.page_id(), Some("100000000000000000001"));
    assert_eq!(rotated.lock().unwrap()[0].name, "SIDCC");
    assert_eq!(
        client.fetch_active_channel(account),
        Err(BrowseError::Http(302))
    );
    assert_eq!(
        client.fetch_active_channel(account),
        Err(BrowseError::InvalidReply)
    );
    // Neither of these makes a request.
    assert_eq!(
        client.fetch_active_channel(BrowseIdentity::PrivateSession),
        Err(BrowseError::PrivateSession)
    );
    assert_eq!(
        client.fetch_active_channel(BrowseIdentity::Account(&jar[3..])),
        Err(BrowseError::SignInRequired)
    );
    let requests = server.finish();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].target, "/");
    assert!(
        requests[0]
            .headers
            .contains("cookie: login_info=login; sapisid=sapisid; __secure-3papisid=p3\r\n")
    );
    assert!(elsewhere.finish().is_empty());
}
