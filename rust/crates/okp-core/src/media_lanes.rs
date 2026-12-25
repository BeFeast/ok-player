//! Two independent playback lanes, Video and Music, sharing one engine.
//!
//! OK Player III keeps a film and an album going side by side: choosing a song
//! while a film plays parks the film (its queue, position and pause state), and
//! the return pill brings it back exactly where it stopped while the song is
//! parked in turn. Only one lane is loaded in the engine at a time; the other
//! is a [`ParkedLane`] snapshot. The queue type is generic so the shell can
//! park its own session playlist without this model knowing it.
//!
//! The Windows shell has its own copy, `MediaLanes.cs`; `tests/fixtures/media_lanes.json`
//! holds both to the same cases.

use serde::{Deserialize, Serialize};

/// Which queue a loaded source belongs to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaLane {
    #[default]
    Video,
    Music,
}

impl MediaLane {
    pub fn other(self) -> Self {
        match self {
            Self::Video => Self::Music,
            Self::Music => Self::Video,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Video => "Video",
            Self::Music => "Music",
        }
    }
}

/// A lane that is not loaded: everything needed to load it again where it was.
#[derive(Debug, Clone, PartialEq)]
pub struct ParkedLane<Q> {
    pub lane: MediaLane,
    pub queue: Q,
    /// Seconds into the current item.
    pub position: f64,
    /// It had loaded and come to `position`. Otherwise that is where it was to go.
    pub arrived: bool,
    /// `position` was set or reached in a private session: see [`crate::queue_handoff`].
    pub private: bool,
    pub paused: bool,
    pub title: String,
}

/// What the shell must do to carry out a lane change.
#[derive(Debug, Clone, PartialEq)]
pub enum LaneChange<Q> {
    /// The target lane is already loaded: replace its queue in place.
    Replace,
    /// Park the loaded lane (the shell hands its snapshot in) and start the
    /// target lane fresh, dropping any older parked copy of the target.
    ParkAndStart,
    /// Park the loaded lane and load this parked snapshot of the target.
    Resume(ParkedLane<Q>),
    /// Nothing parked for that lane.
    Nothing,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MediaLanes<Q> {
    active: MediaLane,
    loaded: bool,
    parked: Option<ParkedLane<Q>>,
}

impl<Q> Default for MediaLanes<Q> {
    fn default() -> Self {
        Self {
            active: MediaLane::Video,
            loaded: false,
            parked: None,
        }
    }
}

impl<Q> MediaLanes<Q> {
    /// The lane of the loaded source (or of the next one when nothing is loaded).
    pub fn active(&self) -> MediaLane {
        self.active
    }

    pub fn parked(&self) -> Option<&ParkedLane<Q>> {
        self.parked.as_ref()
    }

    pub fn parked_mut(&mut self) -> Option<&mut ParkedLane<Q>> {
        self.parked.as_mut()
    }

    pub fn parked_lane(&self) -> Option<MediaLane> {
        self.parked.as_ref().map(|parked| parked.lane)
    }

    /// The engine loaded or lost its source.
    pub fn set_loaded(&mut self, loaded: bool) {
        self.loaded = loaded;
    }

    pub fn is_loaded(&self) -> bool {
        self.loaded
    }

    /// The user starts something new in `lane` (a song, Play album, Open File).
    pub fn plan_start(&self, lane: MediaLane) -> LaneChange<Q> {
        if !self.loaded || self.active == lane {
            LaneChange::Replace
        } else {
            LaneChange::ParkAndStart
        }
    }

    /// Record a fresh start planned by [`Self::plan_start`]. `outgoing` is the
    /// snapshot of the loaded lane when it is being parked.
    pub fn started(&mut self, lane: MediaLane, outgoing: Option<ParkedLane<Q>>) {
        if let Some(outgoing) = outgoing {
            debug_assert_eq!(outgoing.lane, self.active);
            self.parked = Some(outgoing);
        } else if self.parked_lane() == Some(lane) {
            // Starting fresh in the lane that was parked replaces that parked copy.
            self.parked = None;
        }
        self.active = lane;
        self.loaded = true;
    }

    /// The user asks for the parked lane back (the return pill, or Play in a
    /// parked Music bar). Returns the snapshot to load; `outgoing` is parked in
    /// its place when something is loaded.
    pub fn swap(&mut self, outgoing: Option<ParkedLane<Q>>) -> Option<ParkedLane<Q>> {
        let incoming = self.parked.take()?;
        if let Some(outgoing) = outgoing {
            debug_assert_eq!(outgoing.lane, self.active);
            self.parked = Some(outgoing);
        }
        self.active = incoming.lane;
        self.loaded = true;
        Some(incoming)
    }

    /// Plan reaching `lane`: nothing to do when it is loaded, a resume when it is parked.
    pub fn plan_resume(&self, lane: MediaLane) -> LaneChange<Q>
    where
        Q: Clone,
    {
        if self.loaded && self.active == lane {
            return LaneChange::Replace;
        }
        match &self.parked {
            Some(parked) if parked.lane == lane => LaneChange::Resume(parked.clone()),
            _ => LaneChange::Nothing,
        }
    }

    /// `parked` waits from now on, under the lane in front and in place of what waited.
    pub fn park(&mut self, parked: ParkedLane<Q>) {
        debug_assert_ne!(parked.lane, self.active);
        self.parked = Some(parked);
    }

    /// Forget a parked lane (its media was closed for good).
    pub fn drop_parked(&mut self) -> Option<ParkedLane<Q>> {
        self.parked.take()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn park(lane: MediaLane, queue: &str, position: f64) -> ParkedLane<String> {
        ParkedLane {
            lane,
            queue: queue.to_owned(),
            position,
            arrived: true,
            private: false,
            paused: false,
            title: queue.to_owned(),
        }
    }

    #[test]
    fn choosing_a_song_parks_the_film_and_the_pill_swaps_back_and_forth() {
        let mut lanes = MediaLanes::<String>::default();
        assert_eq!(lanes.plan_start(MediaLane::Video), LaneChange::Replace);
        lanes.started(MediaLane::Video, None);

        assert_eq!(lanes.plan_start(MediaLane::Music), LaneChange::ParkAndStart);
        lanes.started(
            MediaLane::Music,
            Some(park(MediaLane::Video, "Interstellar", 4320.0)),
        );
        assert_eq!(lanes.active(), MediaLane::Music);
        assert_eq!(lanes.parked().unwrap().position, 4320.0);

        let film = lanes
            .swap(Some(park(MediaLane::Music, "Alice In Hell", 79.0)))
            .unwrap();
        assert_eq!((film.lane, film.position), (MediaLane::Video, 4320.0));
        assert_eq!(lanes.active(), MediaLane::Video);
        assert_eq!(lanes.parked().unwrap().queue, "Alice In Hell");

        let album = lanes
            .swap(Some(park(MediaLane::Video, "Interstellar", 4400.0)))
            .unwrap();
        assert_eq!((album.lane, album.position), (MediaLane::Music, 79.0));
        assert_eq!(lanes.parked().unwrap().position, 4400.0);
    }

    #[test]
    fn a_new_song_in_the_loaded_music_lane_keeps_the_parked_film() {
        let mut lanes = MediaLanes::<String>::default();
        lanes.started(MediaLane::Video, None);
        lanes.started(
            MediaLane::Music,
            Some(park(MediaLane::Video, "Interstellar", 10.0)),
        );
        assert_eq!(lanes.plan_start(MediaLane::Music), LaneChange::Replace);
        lanes.started(MediaLane::Music, None);
        assert_eq!(lanes.parked_lane(), Some(MediaLane::Video));
    }

    #[test]
    fn starting_the_parked_lane_fresh_drops_its_old_copy() {
        let mut lanes = MediaLanes::<String>::default();
        lanes.started(MediaLane::Music, None);
        lanes.started(MediaLane::Video, Some(park(MediaLane::Music, "Album", 5.0)));
        // Back on video, the user picks a different song: the old album park is replaced
        // by the film, which is parked in turn.
        assert_eq!(lanes.plan_start(MediaLane::Music), LaneChange::ParkAndStart);
        lanes.started(MediaLane::Music, Some(park(MediaLane::Video, "Film", 7.0)));
        assert_eq!(lanes.parked().unwrap().queue, "Film");
    }

    #[test]
    fn resume_plans_follow_what_is_parked() {
        let mut lanes = MediaLanes::<String>::default();
        assert_eq!(lanes.plan_resume(MediaLane::Music), LaneChange::Nothing);
        lanes.started(MediaLane::Music, None);
        lanes.started(MediaLane::Video, Some(park(MediaLane::Music, "Album", 5.0)));
        assert!(
            matches!(lanes.plan_resume(MediaLane::Music), LaneChange::Resume(p) if p.position == 5.0)
        );
        assert_eq!(lanes.plan_resume(MediaLane::Video), LaneChange::Replace);
        assert!(lanes.swap(None).is_some());
        assert!(lanes.swap(None).is_none());
    }

    #[derive(Deserialize)]
    struct Case {
        name: String,
        steps: Vec<Step>,
    }

    #[derive(Deserialize)]
    struct Step {
        r#do: String,
        lane: Option<MediaLane>,
        queue: Option<String>,
        /// Where the queue in front was when this happened.
        #[serde(default)]
        left: f64,
        front: Option<String>,
        active: MediaLane,
        parked: Option<Waiting>,
    }

    #[derive(Debug, PartialEq, Deserialize)]
    struct Waiting {
        queue: String,
        lane: MediaLane,
        position: f64,
    }

    /// The cases the Windows shell is held to as well (`MediaLanesTests.cs`).
    #[test]
    fn the_shared_cases() {
        let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/media_lanes.json");
        let json = std::fs::read_to_string(file).expect("the shared cases");
        let cases: Vec<Case> = serde_json::from_str(&json).expect("readable cases");
        assert!(!cases.is_empty());
        for Case { name, steps } in cases {
            let mut lanes = MediaLanes::<String>::default();
            let mut front: Option<String> = None;
            for (index, step) in steps.into_iter().enumerate() {
                let active = lanes.active();
                let outgoing = front.as_deref().map(|queue| park(active, queue, step.left));
                match step.r#do.as_str() {
                    "choose" => {
                        let lane = step.lane.expect("a lane");
                        let parks = lanes.plan_start(lane) == LaneChange::ParkAndStart;
                        lanes.started(lane, outgoing.filter(|_| parks));
                        front = step.queue;
                    }
                    "return" => front = lanes.swap(outgoing).map(|back| back.queue),
                    "close" => {
                        lanes.set_loaded(false);
                        front = None;
                    }
                    other => panic!("unknown step {other}"),
                }
                let parked = lanes.parked().map(|parked| Waiting {
                    queue: parked.queue.clone(),
                    lane: parked.lane,
                    position: parked.position,
                });
                assert_eq!(front, step.front, "{name}, step {index}");
                assert_eq!(lanes.active(), step.active, "{name}, step {index}");
                assert_eq!(parked, step.parked, "{name}, step {index}");
                assert_eq!(lanes.is_loaded(), front.is_some(), "{name}, step {index}");
            }
        }
    }
}
