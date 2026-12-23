//! YouTube's "Jump ahead" points: the white dot on its timeline. YouTube finds the stretch that
//! viewers jump over (usually an ad inside the video, sometimes an intro) and says where it
//! ends. The public `/youtubei/v1/next` reply carries the points for its phone clients, without
//! an account; the web client gets them only when signed in.
//!
//! A video without such points can still have an ad its publisher marked with a chapter
//! ("Ad Spot", "Реклама"). That chapter then gives the same kind of point.

use std::time::Duration;

use serde_json::{Value, json};

use crate::chapter_math::DEFAULT_EPSILON;
use crate::youtube_access::youtube_video_id;

const NEXT_URL: &str = "https://www.youtube.com/youtubei/v1/next?prettyPrint=false";
const CLIENT_NAME: &str = "IOS";
const CLIENT_VERSION: &str = "20.49.6";
/// The whole reply is over 6 MB; these fields of it are a few kilobytes.
const FIELDS: &str = "playerOverlays.playerOverlayRenderer.playerOverlayLayerRenderers.\
playerOverlayLayerRenderer.featurePlayerOverlayRenderers.featurePlayerOverlayRenderer.content.\
elementRenderer.newElement.type.componentType.model.timelyActionsOverlayModel.\
timelyActionsOverlayData.primaryTimelyActions(cueRange(startTimeMilliseconds,\
endTimeMilliseconds),smartSkipMetadata)";
const WAIT: Duration = Duration::from_secs(10);
const MAX_REPLY: u64 = 512 * 1024;
const MAX_POINTS: usize = 50;
const MAX_DEPTH: usize = 40;

/// One stretch to jump over, in seconds from the start of the video.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JumpPoint {
    /// The jump is offered from here...
    pub start: f64,
    /// ...until here, a little before the target.
    pub offer_end: f64,
    /// Where the dot stands and the jump lands.
    pub target: f64,
}

/// The points YouTube gives for a video page. Blocks; `None` when YouTube did not answer.
/// Sent without cookies: it names the video and nothing about the viewer.
#[must_use]
pub fn fetch(page_url: &str) -> Option<Vec<JumpPoint>> {
    let video_id = youtube_video_id(page_url)?;
    let payload = json!({
        "videoId": video_id,
        "context": {"client": {
            "clientName": CLIENT_NAME, "clientVersion": CLIENT_VERSION, "hl": "en",
        }}
    });
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(WAIT))
            .max_redirects(0)
            .build(),
    );
    let mut reply = agent
        .post(NEXT_URL)
        .header("Content-Type", "application/json")
        .header("User-Agent", "Mozilla/5.0")
        .header("X-Goog-FieldMask", FIELDS)
        .send(payload.to_string().as_bytes())
        .ok()?;
    let bytes = reply
        .body_mut()
        .with_config()
        .limit(MAX_REPLY)
        .read_to_vec()
        .ok()?;
    Some(from_next_reply(&serde_json::from_slice(&bytes).ok()?))
}

/// The points in a `/next` reply, by start.
#[must_use]
pub fn from_next_reply(reply: &Value) -> Vec<JumpPoint> {
    fn millis(value: Option<&Value>) -> Option<f64> {
        let value = value?;
        let millis = value
            .as_f64()
            .or_else(|| value.as_str().and_then(|text| text.parse().ok()))?;
        (millis.is_finite() && millis >= 0.0).then_some(millis / 1000.0)
    }
    fn point(action: &Value) -> Option<JumpPoint> {
        let skip = action.pointer("/smartSkipMetadata/smartSkipData")?;
        let start = millis(skip.get("startMillis"))?;
        let target = millis(skip.get("endMillis"))?;
        let offer_end =
            millis(action.pointer("/cueRange/endTimeMilliseconds")).unwrap_or(target - SKIP_TAIL);
        (start < offer_end && offer_end <= target).then_some(JumpPoint {
            start,
            offer_end,
            target,
        })
    }
    fn walk(node: &Value, depth: usize, points: &mut Vec<JumpPoint>) {
        if depth > MAX_DEPTH || points.len() >= MAX_POINTS {
            return;
        }
        match node {
            Value::Object(map) => {
                points.extend(point(node));
                map.values()
                    .for_each(|child| walk(child, depth + 1, points));
            }
            Value::Array(items) => items.iter().for_each(|item| walk(item, depth + 1, points)),
            _ => {}
        }
    }
    let mut points = Vec::new();
    walk(reply, 0, &mut points);
    points.sort_by(|a, b| a.start.total_cmp(&b.start));
    points
}

/// Chapter titles that name an ad and nothing else, lower case, without outer punctuation.
/// Matched whole: a chapter such as "How to find sponsors" is the video itself.
const AD_TITLES: &[&str] = &[
    "ad",
    "ads",
    "ad break",
    "ad read",
    "ad segment",
    "ad spot",
    "advert",
    "advertisement",
    "commercial break",
    "paid promotion",
    "sponsor",
    "sponsors",
    "sponsored",
    "sponsored segment",
    "sponsor break",
    "sponsor message",
    "sponsor read",
    "sponsor segment",
    "sponsor spot",
    "sponsorship",
    "our sponsor",
    "our sponsors",
    "today's sponsor",
    "video sponsor",
    "a word from our sponsor",
    "a word from our sponsors",
    "word from our sponsor",
    "message from our sponsor",
    "a message from our sponsor",
    "реклама",
    "рекламная вставка",
    "рекламная интеграция",
    "рекламная пауза",
    "рекламный блок",
    "спонсор",
    "спонсор видео",
    "спонсор выпуска",
    "наш спонсор",
    "פרסומת",
    "חסות",
];

/// Whether a chapter title says that the chapter is an ad: one of [`AD_TITLES`], alone or as
/// a label before a colon ("Sponsor: Brand"), or "Sponsored by Brand".
fn is_ad_title(title: &str) -> bool {
    let title = title.to_lowercase().replace('’', "'");
    let label = title.split(':').next().unwrap_or_default();
    let label = label.trim_matches(|c: char| !c.is_alphanumeric());
    AD_TITLES.contains(&label) || label.starts_with("sponsored by ")
}

/// The ads the publisher marked among `chapters` (start and title, ascending). Neighbouring ad
/// chapters are one ad. An ad in the last chapter has no marked end, so it is left out.
#[must_use]
pub fn from_ad_chapters<T: AsRef<str>>(chapters: &[(f64, Option<T>)]) -> Vec<JumpPoint> {
    let mut points: Vec<JumpPoint> = Vec::new();
    for pair in chapters.windows(2) {
        let (start, target) = (pair[0].0, pair[1].0);
        let marked = pair[0]
            .1
            .as_ref()
            .is_some_and(|title| is_ad_title(title.as_ref()));
        if !marked || !start.is_finite() || !target.is_finite() || start < 0.0 || target <= start {
            continue;
        }
        let offer_end = target - SKIP_TAIL;
        match points.last_mut() {
            Some(last) if last.target == start => {
                (last.offer_end, last.target) = (offer_end, target)
            }
            _ => points.push(JumpPoint {
                start,
                offer_end,
                target,
            }),
        }
    }
    points
}

/// What the player offers at the current position.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum JumpOffer {
    /// Inside a stretch: jump to its end.
    Ahead { to: f64 },
    /// Just jumped: return to where the jump was made.
    Back { to: f64 },
}

/// An offer this close to the target would only flash.
const SKIP_TAIL: f64 = 1.0;
/// How much of the video plays after a jump before the way back is withdrawn.
const BACK_WINDOW: f64 = 8.0;
/// Playback may run on this long before the jump lands.
const LANDING_SLACK: f64 = 5.0;

#[derive(Debug, Clone, Copy)]
struct Jumped {
    from: f64,
    to: f64,
    landed: bool,
}

/// The offers for one video.
#[derive(Debug, Default)]
pub struct JumpAhead {
    points: Vec<JumpPoint>,
    jumped: Option<Jumped>,
}

impl JumpAhead {
    /// Another video is open, or its points have arrived.
    pub fn set_points(&mut self, points: Vec<JumpPoint>) {
        self.points = points;
        self.jumped = None;
    }

    /// Where the dot stands while the playhead is inside a stretch.
    #[must_use]
    pub fn dot(&self, position: f64) -> Option<f64> {
        self.points
            .iter()
            .find(|point| position + DEFAULT_EPSILON >= point.start && position < point.target)
            .map(|point| point.target)
    }

    /// The offer at `position`.
    pub fn offer(&mut self, position: f64) -> Option<JumpOffer> {
        if let Some(jumped) = self.jumped.as_mut() {
            if (jumped.to - 1.0..=jumped.to + BACK_WINDOW).contains(&position) {
                jumped.landed = true;
                return Some(JumpOffer::Back { to: jumped.from });
            }
            let on_the_way = !jumped.landed
                && (jumped.from - 1.0..=jumped.from + LANDING_SLACK).contains(&position);
            if on_the_way {
                return Some(JumpOffer::Back { to: jumped.from });
            }
            self.jumped = None;
        }
        self.points
            .iter()
            .find(|point| position + DEFAULT_EPSILON >= point.start && position < point.offer_end)
            .map(|point| JumpOffer::Ahead { to: point.target })
    }

    /// Take the current offer. Returns the position to seek to.
    pub fn take(&mut self, position: f64) -> Option<f64> {
        match self.offer(position)? {
            JumpOffer::Ahead { to } => {
                self.jumped = Some(Jumped {
                    from: position,
                    to,
                    landed: false,
                });
                Some(to)
            }
            JumpOffer::Back { to } => {
                self.jumped = None;
                Some(to)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point(start: f64, offer_end: f64, target: f64) -> JumpPoint {
        JumpPoint {
            start,
            offer_end,
            target,
        }
    }

    /// The shape YouTube sends: numbers in the skip data, strings in the cue range.
    fn action(start: u64, cue_end: u64, end: u64) -> Value {
        json!({
            "cueRange": {
                "startTimeMilliseconds": start.to_string(),
                "endTimeMilliseconds": cue_end.to_string(),
            },
            "smartSkipMetadata": {"smartSkipData": {"startMillis": start, "endMillis": end}},
        })
    }

    fn reply(actions: Vec<Value>) -> Value {
        json!({"playerOverlays": {"playerOverlayRenderer": {"playerOverlayLayerRenderers": [
            {"playerOverlayLayerRenderer": {"timelyActionsOverlayData": {
                "primaryTimelyActions": actions,
            }}},
        ]}}})
    }

    #[test]
    fn the_reply_gives_every_point_by_start() {
        // The intro comes last in YouTube's own order.
        let points = from_next_reply(&reply(vec![
            action(37_120, 72_200, 82_200),
            action(0, 24_000, 34_000),
        ]));
        assert_eq!(points, [point(0.0, 24.0, 34.0), point(37.12, 72.2, 82.2)]);
    }

    #[test]
    fn a_reply_without_usable_points_gives_none() {
        for reply in [
            json!({}),
            reply(vec![]),
            reply(vec![json!({"cueRange": {"startTimeMilliseconds": "5000"}})]),
            reply(vec![action(80_000, 70_000, 60_000)]),
            reply(vec![json!({"smartSkipMetadata": {"smartSkipData": {
                "startMillis": -1, "endMillis": "soon",
            }}})]),
        ] {
            assert_eq!(from_next_reply(&reply), [], "{reply}");
        }
    }

    #[test]
    fn an_ad_chapter_ends_where_the_next_one_starts() {
        let chapters = [
            (0.0, Some("Welcome")),
            (34.0, Some("Ad Spot")),
            (87.0, Some("Question 1")),
            (200.0, Some("[Реклама]")),
            (230.0, Some("Sponsor: Brand")),
            (260.0, Some("Question 2")),
            (300.0, Some("Sponsor")),
        ];
        // Neighbouring ads are one; the ad in the last chapter has no marked end.
        assert_eq!(
            from_ad_chapters(&chapters),
            [point(34.0, 86.0, 87.0), point(200.0, 259.0, 260.0)]
        );
    }

    #[test]
    fn a_chapter_about_ads_is_not_an_ad() {
        for title in [
            "How to find podcast sponsors",
            "Pleasing A Sponsor",
            "Полезная реклама",
            "SOC as Advertised?",
            "Adventure",
            "",
        ] {
            let chapters = [(10.0, Some(title)), (60.0, Some("Next"))];
            assert_eq!(from_ad_chapters(&chapters), [], "{title}");
        }
        assert_eq!(from_ad_chapters::<&str>(&[(10.0, None), (60.0, None)]), []);
    }

    fn sample() -> JumpAhead {
        let mut jumps = JumpAhead::default();
        jumps.set_points(vec![point(37.12, 72.2, 82.2)]);
        jumps
    }

    #[test]
    fn the_dot_stands_at_the_target_while_the_stretch_plays() {
        let jumps = sample();
        assert_eq!(jumps.dot(30.0), None);
        assert_eq!(jumps.dot(40.0), Some(82.2));
        // The button is gone by now, the dot is still ahead.
        assert_eq!(jumps.dot(80.0), Some(82.2));
        assert_eq!(jumps.dot(82.2), None);
    }

    #[test]
    fn the_jump_is_offered_only_inside_its_range() {
        let mut jumps = sample();
        assert_eq!(jumps.offer(30.0), None);
        assert_eq!(jumps.offer(40.0), Some(JumpOffer::Ahead { to: 82.2 }));
        assert_eq!(jumps.offer(75.0), None);
        assert_eq!(jumps.take(75.0), None);
    }

    #[test]
    fn a_jump_can_be_undone_for_a_few_seconds_after_it_lands() {
        let mut jumps = sample();
        let back = Some(JumpOffer::Back { to: 47.0 });
        assert_eq!(jumps.take(47.0), Some(82.2));
        // The player still reports the old position while the seek is on its way.
        assert_eq!(jumps.offer(47.4), back);
        assert_eq!(jumps.offer(82.2), back);
        assert_eq!(jumps.offer(90.0), back);
        assert_eq!(jumps.offer(91.0), None);

        assert_eq!(jumps.take(47.0), Some(82.2));
        assert_eq!(jumps.take(83.0), Some(47.0));
        assert_eq!(jumps.offer(47.0), Some(JumpOffer::Ahead { to: 82.2 }));
    }

    #[test]
    fn seeking_elsewhere_or_opening_another_video_forgets_the_way_back() {
        let mut jumps = sample();
        jumps.take(47.0);
        assert_eq!(jumps.offer(500.0), None);
        assert_eq!(jumps.offer(84.0), None);

        jumps.take(47.0);
        jumps.set_points(Vec::new());
        assert_eq!(jumps.offer(84.0), None);
        assert_eq!(jumps.dot(47.0), None);
    }
}
