//! A premiere or a live stream on YouTube that has not begun (#1897).
//!
//! yt-dlp refuses it, so it comes as a failed open. For the viewer it is no failure: a card says what
//! will be there and when, and the player opens it by itself when it starts.
//!
//! There is no network and no clock here. A shell hands in the page of the video and two clocks, the
//! time of day and one that nobody can set, and does what [`Waiting::tick`] says. Each try asks
//! YouTube, so they are few: from the scheduled time on once a minute, and later on less often.

use serde::Serialize;

use crate::youtube_access::youtube_video_id;

/// What was opened and has not begun.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Upcoming {
    pub video: String,
    /// A finished film with a time of its own, and not a live stream.
    pub is_premiere: bool,
}

impl Upcoming {
    /// None for any other failure. `message` has the reason that yt-dlp gave.
    #[must_use]
    pub fn from_failure(location: &str, message: &str) -> Option<Self> {
        let message = message.to_lowercase();
        let is_premiere =
            message.contains("premieres in") || message.contains("premiere will begin");
        if !is_premiere && !message.contains("live event will begin") {
            return None;
        }
        Some(Self {
            video: youtube_video_id(location)?,
            is_premiere,
        })
    }

    #[must_use]
    pub fn heading(&self) -> &'static str {
        if self.is_premiere {
            "This premiere hasn’t started yet"
        } else {
            "This live stream hasn’t started yet"
        }
    }

    #[must_use]
    pub fn page(&self) -> String {
        format!("https://www.youtube.com/watch?v={}", self.video)
    }
}

/// What the page of the video says of it. A page that lacks something does not make it untrue.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Details {
    pub title: Option<String>,
    pub channel: Option<String>,
    /// In seconds since 1970.
    pub start: Option<i64>,
}

/// So far behind the name of the video its own details can be.
const NEAR: usize = 40_000;

impl Details {
    /// The page has other videos too, and some of them wait for a start of their own.
    #[must_use]
    pub fn from_page(video: &str, page: &str) -> Self {
        let details = after(page, &format!(r#""videoDetails":{{"videoId":"{video}""#));
        let slate = after(
            page,
            &format!(r#""liveStreamabilityRenderer":{{"videoId":"{video}""#),
        );
        // Up to the next video.
        let slate = slate.map(|it| it.split(r#""videoId":""#).next().unwrap_or_default());
        let start = slate.and_then(|it| text(it, "scheduledStartTime"));
        Self {
            title: details.and_then(|it| text(it, "title")),
            channel: details.and_then(|it| text(it, "author")),
            start: start.and_then(|it| it.parse().ok()).filter(|it| *it > 0),
        }
    }

    fn update(&mut self, newer: Self) {
        self.title = newer.title.or(self.title.take());
        self.channel = newer.channel.or(self.channel.take());
        self.start = newer.start.or(self.start);
    }
}

/// What follows `mark` in the page, not too far.
fn after<'a>(page: &'a str, mark: &str) -> Option<&'a str> {
    let rest = &page[page.find(mark)? + mark.len()..];
    let end = rest.char_indices().map(|(at, _)| at).nth(NEAR);
    Some(end.map_or(rest, |end| &rest[..end]))
}

/// The first string field of this name, read as JSON.
fn text(json: &str, name: &str) -> Option<String> {
    let mark = format!(r#""{name}":"#);
    let value = &json[json.find(&mark)? + mark.len()..];
    let mut value = serde_json::Deserializer::from_str(value).into_iter::<String>();
    value.next()?.ok().filter(|it| !it.is_empty())
}

/// How long until `start`, or None when it has come.
#[must_use]
pub fn left(start: i64, now: f64) -> Option<String> {
    let seconds = (start as f64 - now).ceil();
    if seconds < 1.0 {
        return None;
    }
    let seconds = seconds as i64;
    let (days, hours, minutes) = (seconds / 86_400, seconds / 3_600 % 24, seconds / 60 % 60);
    Some(if days > 0 {
        format!("{days} d {hours} h {minutes} min")
    } else if hours > 0 {
        format!("{hours} h {minutes} min")
    } else {
        format!("{minutes}:{:02}", seconds % 60)
    })
}

/// What a shell does after a look at the clocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Step {
    /// Read the page, and hand it in with [`Waiting::told`].
    pub reads_page: bool,
    /// Open the video. The card stays until it plays: see [`Waiting::is_trying`].
    pub tries: bool,
}

/// The wait for one video, from its card to its start.
#[derive(Clone, Debug, PartialEq)]
pub struct Waiting {
    upcoming: Upcoming,
    details: Details,
    /// On the clock that nobody can set.
    next_page: f64,
    next_try: f64,
    /// How often the page was read without a start in it.
    blind: u32,
    /// The first try after the start, on the same clock.
    trying_since: Option<f64>,
    is_trying: bool,
}

/// Between tries of a video whose start is not known.
const BLIND_TRY: f64 = 600.0;
/// Between tries after the start, and how long that goes on. Whoever is later than that has moved it.
const TRY: f64 = 60.0;
const SOON: f64 = 1_800.0;
const LATER_TRY: f64 = 300.0;
/// A start that is known can be moved. It is read again each hour, shortly before it, and after it.
const PAGE: f64 = 3_600.0;
const SHORTLY: f64 = 600.0;

impl Waiting {
    /// The card comes up at `uptime`. The open that failed was a try.
    #[must_use]
    pub fn new(upcoming: Upcoming, uptime: f64) -> Self {
        Self {
            upcoming,
            details: Details::default(),
            next_page: uptime,
            next_try: uptime + BLIND_TRY,
            blind: 0,
            trying_since: None,
            is_trying: false,
        }
    }

    #[must_use]
    pub fn upcoming(&self) -> &Upcoming {
        &self.upcoming
    }

    #[must_use]
    pub fn details(&self) -> &Details {
        &self.details
    }

    /// The player has opened the video by itself and does not know yet. The card stays meanwhile.
    #[must_use]
    pub fn is_trying(&self) -> bool {
        self.is_trying
    }

    /// The last line of the card.
    #[must_use]
    pub fn outlook(&self, now: f64) -> String {
        match self.details.start.map(|start| left(start, now)) {
            Some(Some(left)) => format!("In {left}. It will play here by itself."),
            Some(None) => "Starting any moment. It will play here by itself.".to_owned(),
            None => "It will play here by itself when it starts.".to_owned(),
        }
    }

    /// Once a second. `now`: seconds since 1970. `uptime`: a clock that also runs while the computer
    /// sleeps, and that nobody can set.
    pub fn tick(&mut self, now: f64, uptime: f64) -> Step {
        let mut step = Step::default();
        if uptime >= self.next_page {
            step.reads_page = true;
            // Until the page has answered.
            self.blind = self.blind.saturating_add(1);
            self.next_page = uptime + self.page_pause(now);
        }
        let has_come = self.details.start.is_none_or(|start| now >= start as f64);
        if has_come && !self.is_trying && uptime >= self.next_try {
            step.tries = true;
            self.is_trying = true;
            self.next_try = uptime
                + if self.details.start.is_none() {
                    BLIND_TRY
                } else {
                    let since = *self.trying_since.get_or_insert(uptime);
                    if uptime - since < SOON {
                        TRY
                    } else {
                        LATER_TRY
                    }
                };
        }
        step
    }

    fn page_pause(&self, now: f64) -> f64 {
        let Some(start) = self.details.start else {
            // 15 s first, and then longer and longer.
            return (15.0 * 2_f64.powi(self.blind.clamp(1, 7) as i32 - 1)).min(BLIND_TRY);
        };
        let until = start as f64 - now;
        if until > SHORTLY {
            // The last one is shortly before the start.
            (until - SHORTLY).clamp(1.0, PAGE)
        } else if until > 0.0 {
            until + LATER_TRY
        } else {
            LATER_TRY
        }
    }

    /// The page has been read.
    pub fn told(&mut self, details: Details, now: f64, uptime: f64) {
        let before = self.details.start;
        self.details.update(details);
        if self.details.start.is_none() {
            return;
        }
        if self.details.start != before {
            // Not known until now, or moved: it is tried as soon as it comes.
            (self.next_try, self.trying_since) = (uptime, None);
        }
        self.next_page = uptime + self.page_pause(now);
    }

    /// The try has failed for the same reason.
    pub fn failed_again(&mut self) {
        self.is_trying = false;
    }

    /// The computer was asleep. What was due meanwhile is due now.
    pub fn woke(&mut self, uptime: f64) {
        self.next_page = uptime;
        self.blind = 0;
        if self.details.start.is_some() {
            self.next_try = uptime;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const START: i64 = 1_798_963_200;

    fn film() -> Upcoming {
        let location = "https://www.youtube.com/watch?v=abcdefghijk&t=3";
        Upcoming::from_failure(location, "yt-dlp: Premieres in 2 days").unwrap()
    }

    fn known(start: i64) -> Details {
        Details {
            title: Some("Film".to_owned()),
            channel: Some("Channel".to_owned()),
            start: Some(start),
        }
    }

    /// Runs the clocks from `from` to `to` seconds after START, with each try refused. Returns when it
    /// tried and when it read the page, which says `page`.
    fn run(waiting: &mut Waiting, from: i64, to: i64, page: &Details) -> (Vec<i64>, Vec<i64>) {
        let (mut tries, mut pages) = (vec![], vec![]);
        for at in from..to {
            let (now, uptime) = ((START + at) as f64, (at + 1_000_000) as f64);
            let step = waiting.tick(now, uptime);
            if step.reads_page {
                pages.push(at);
                waiting.told(page.clone(), now, uptime);
            }
            if step.tries {
                tries.push(at);
                waiting.failed_again();
            }
        }
        (tries, pages)
    }

    #[test]
    fn a_video_that_has_not_begun_is_told_from_a_failure() {
        assert_eq!(film().video, "abcdefghijk");
        assert!(film().is_premiere);
        let short = "https://youtu.be/abcdefghijk";
        let live = Upcoming::from_failure(short, "This live event will begin in 3 hours.").unwrap();
        assert!(!live.is_premiere);
        assert_ne!(live.heading(), film().heading());
        assert_eq!(Upcoming::from_failure(short, "Private video"), None);
        let other = "https://example.org/watch?v=abcdefghijk";
        assert_eq!(Upcoming::from_failure(other, "Premieres in 2 days"), None);
    }

    #[test]
    fn the_page_tells_of_this_video_and_not_of_another() {
        let page = r#"{"title":"Another","videoDetails":{"videoId":"abcdefghijk","title":"A \"film\" \u0026 more","author":"The channel"},
            "liveStreamabilityRenderer":{"videoId":"zyxwvutsrqp","x":{"scheduledStartTime":"1700000000"}},
            "liveStreamabilityRenderer":{"videoId":"abcdefghijk","offlineSlate":{"scheduledStartTime":"1798963200"}},
            "liveStreamabilityRenderer":{"videoId":"nodatehere1","offlineSlate":{}},
            "a":{"videoId":"zyxwvutsrqp","scheduledStartTime":"1700000000"}}"#;
        let details = Details::from_page("abcdefghijk", page);
        assert_eq!(details.title.as_deref(), Some("A \"film\" & more"));
        assert_eq!(details.channel.as_deref(), Some("The channel"));
        assert_eq!(details.start, Some(START));
        assert_eq!(Details::from_page("nodatehere1", page), Details::default());
        assert_eq!(Details::from_page("abcdefghijk", "{}"), Details::default());
        // A page that breaks off, also in the middle of a letter of two bytes.
        for end in 0..page.len() {
            let _ = Details::from_page("abcdefghijk", &page[..end]);
        }
        let long = format!(
            r#""videoDetails":{{"videoId":"abcdefghijk","x":"{}"}}"#,
            "й".repeat(NEAR)
        );
        assert_eq!(Details::from_page("abcdefghijk", &long).title, None);
    }

    #[test]
    fn the_time_that_is_left() {
        let left = |seconds: i64| left(START, (START - seconds) as f64);
        assert_eq!(left(93_780).as_deref(), Some("1 d 2 h 3 min"));
        assert_eq!(left(7_260).as_deref(), Some("2 h 1 min"));
        assert_eq!(left(65).as_deref(), Some("1:05"));
        assert_eq!(left(0), None);
        assert_eq!(left(-5), None);
    }

    #[test]
    fn it_is_tried_from_the_start_on_and_not_before() {
        let mut waiting = Waiting::new(film(), (1_000_000 - 7_200) as f64);
        let (tries, pages) = run(&mut waiting, -7_200, 200, &known(START));
        assert_eq!(tries, [0, 60, 120, 180]);
        assert_eq!(pages[..3], [-7_200, -3_600, -600], "it can be moved");
        assert_eq!(
            waiting.outlook(START as f64),
            "Starting any moment. It will play here by itself."
        );
    }

    #[test]
    fn a_start_that_was_moved_is_followed() {
        let mut waiting = Waiting::new(film(), (1_000_000 - 7_200) as f64);
        run(&mut waiting, -7_200, -3_600, &known(START));
        // Earlier by half an hour.
        let (tries, _) = run(&mut waiting, -3_600, -1_700, &known(START - 1_800));
        assert_eq!(tries, [-1_800, -1_740]);
        // Later, which is told only after the time that was known.
        let mut waiting = Waiting::new(film(), (1_000_000 - 100) as f64);
        run(&mut waiting, -100, 0, &known(START));
        let (tries, _) = run(&mut waiting, 0, 4_000, &known(START + 3_600));
        let before: Vec<_> = tries.iter().filter(|at| **at < 3_600).collect();
        assert!(before.len() <= 6, "{before:?}");
        assert_eq!(tries[before.len()], 3_600);
    }

    #[test]
    fn whoever_is_very_late_is_asked_less_often() {
        let mut waiting = Waiting::new(film(), 1_000_000.0);
        let (tries, pages) = run(&mut waiting, 0, 7_200, &known(START));
        assert_eq!(tries.len(), 30 + 18);
        assert!(pages.len() <= 25, "{}", pages.len());
    }

    #[test]
    fn without_a_start_the_pauses_grow() {
        let mut waiting = Waiting::new(film(), (1_000_000 - 3_000) as f64);
        let (tries, pages) = run(&mut waiting, -3_000, 0, &Details::default());
        let pauses: Vec<_> = pages.windows(2).map(|it| it[1] - it[0]).collect();
        assert_eq!(pauses[..6], [15, 30, 60, 120, 240, 480]);
        assert!(pauses[6..].iter().all(|it| *it == 600), "{pauses:?}");
        assert_eq!(tries, [-2_400, -1_800, -1_200, -600]);
        assert_eq!(
            waiting.outlook(0.0),
            "It will play here by itself when it starts."
        );
        // It becomes known after its time: at once.
        let (tries, _) = run(&mut waiting, 0, 700, &known(START));
        assert!(!tries.is_empty());
    }

    #[test]
    fn a_page_that_lacks_something_does_not_take_it_away() {
        let mut waiting = Waiting::new(film(), 0.0);
        waiting.told(known(START), 0.0, 0.0);
        waiting.told(Details::default(), 0.0, 1.0);
        assert_eq!(waiting.details(), &known(START));
    }

    #[test]
    fn one_try_at_a_time_and_the_card_stays_meanwhile() {
        let mut waiting = Waiting::new(film(), 0.0);
        waiting.told(known(START), START as f64, 0.0);
        assert!(waiting.tick(START as f64, 0.0).tries);
        assert!(waiting.is_trying());
        for second in 1..200 {
            let step = waiting.tick((START + second) as f64, second as f64);
            assert!(!step.tries, "the one before has not ended");
        }
        waiting.failed_again();
        assert!(!waiting.is_trying());
        assert!(waiting.tick((START + 200) as f64, 200.0).tries);
    }

    #[test]
    fn a_clock_that_is_set_back_or_a_sleep_delays_no_try() {
        let mut waiting = Waiting::new(film(), 0.0);
        waiting.told(known(START), START as f64, 0.0);
        assert!(waiting.tick(START as f64, 0.0).tries);
        waiting.failed_again();
        // An hour back, and the page says that it has begun by then.
        waiting.told(known(START - 7_200), (START - 3_600) as f64, 30.0);
        assert!(waiting.tick((START - 3_600) as f64, 60.0).tries);
        waiting.failed_again();
        waiting.woke(70.0);
        let step = waiting.tick(START as f64, 70.0);
        assert!(step.tries && step.reads_page);
    }
}
