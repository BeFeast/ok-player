//! What may be drawn over the playback canvas: the lyrics sheet of a song, and the paused,
//! loading, buffering and failure cues.
//!
//! These layers belong to the canvas, not to the window. A browse page can cover the canvas
//! while the media behind it keeps its state, so each layer needs to know who owns the window
//! before it shows: a cue left over a page hides its content, and one that takes input leaves
//! the page, its navigation and the window controls dead.

use crate::network_media::MediaLoadState;

/// The surface that owns the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasOwner {
    /// The playback canvas with its full transport.
    Player,
    /// The canvas in the small always-on-top window, which draws its own large play button.
    MiniPlayer,
    /// A music page of the album that is playing. It is where the album's state is read.
    MusicPage,
    /// Any other browse page.
    BrowsePage,
}

/// The cue in the middle of the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CanvasCue {
    Paused,
    Loading,
    /// Open media waits for the network ([`crate::network_wait`]).
    Buffering,
    Failed,
}

/// The state the layers are projected from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasInputs {
    pub owner: CanvasOwner,
    pub has_media: bool,
    /// The media is a song with a lyrics sheet to show.
    pub song: bool,
    pub load_state: MediaLoadState,
    pub paused: bool,
    /// Playback has waited for the network long enough to say so.
    pub buffering: bool,
}

/// The layers to draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CanvasLayers {
    pub lyrics: bool,
    pub cue: Option<CanvasCue>,
    /// The cue takes every press on the canvas, so a press beside the failure card does not
    /// play or pause media that never opened. Otherwise only the card itself takes input.
    pub cue_blocks_canvas: bool,
}

/// Project the playback state onto the layers over the canvas.
#[must_use]
pub fn project(inputs: CanvasInputs) -> CanvasLayers {
    let on_canvas = matches!(inputs.owner, CanvasOwner::Player | CanvasOwner::MiniPlayer);
    let cue = match inputs.load_state {
        MediaLoadState::Failed => Some(CanvasCue::Failed),
        MediaLoadState::Loading if inputs.has_media => Some(CanvasCue::Loading),
        // The lyrics, the mini player and the pages show the pause themselves.
        MediaLoadState::Playing
            if inputs.has_media
                && inputs.paused
                && !inputs.song
                && inputs.owner == CanvasOwner::Player =>
        {
            Some(CanvasCue::Paused)
        }
        MediaLoadState::Playing if inputs.has_media && inputs.buffering && !inputs.paused => {
            Some(CanvasCue::Buffering)
        }
        _ => None,
    }
    .filter(|_| inputs.owner != CanvasOwner::BrowsePage);
    CanvasLayers {
        lyrics: inputs.song && on_canvas,
        cue,
        cue_blocks_canvas: cue == Some(CanvasCue::Failed) && on_canvas,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWNERS: [CanvasOwner; 4] = [
        CanvasOwner::Player,
        CanvasOwner::MiniPlayer,
        CanvasOwner::MusicPage,
        CanvasOwner::BrowsePage,
    ];

    fn layers(owner: CanvasOwner, load_state: MediaLoadState, song: bool) -> CanvasLayers {
        project(CanvasInputs {
            owner,
            has_media: true,
            song,
            load_state,
            paused: true,
            buffering: false,
        })
    }

    #[test]
    fn a_browse_page_is_never_covered() {
        for load_state in [
            MediaLoadState::Idle,
            MediaLoadState::Loading,
            MediaLoadState::Playing,
            MediaLoadState::Failed,
        ] {
            for song in [false, true] {
                assert_eq!(
                    layers(CanvasOwner::BrowsePage, load_state, song),
                    CanvasLayers::default(),
                    "{load_state:?} song={song}"
                );
            }
        }
    }

    #[test]
    fn a_failure_shows_where_the_media_is_and_blocks_only_the_canvas() {
        for (owner, cue, blocks) in [
            (CanvasOwner::Player, Some(CanvasCue::Failed), true),
            (CanvasOwner::MiniPlayer, Some(CanvasCue::Failed), true),
            (CanvasOwner::MusicPage, Some(CanvasCue::Failed), false),
            (CanvasOwner::BrowsePage, None, false),
        ] {
            let layers = layers(owner, MediaLoadState::Failed, false);
            assert_eq!(
                (layers.cue, layers.cue_blocks_canvas),
                (cue, blocks),
                "{owner:?}"
            );
        }
    }

    #[test]
    fn a_failed_open_without_media_still_shows_its_card() {
        let layers = project(CanvasInputs {
            owner: CanvasOwner::Player,
            has_media: false,
            song: false,
            load_state: MediaLoadState::Failed,
            paused: false,
            buffering: false,
        });
        assert_eq!(layers.cue, Some(CanvasCue::Failed));
    }

    #[test]
    fn the_paused_cue_stays_off_everything_that_shows_the_pause_itself() {
        for owner in OWNERS {
            for song in [false, true] {
                let expected = (owner == CanvasOwner::Player && !song).then_some(CanvasCue::Paused);
                assert_eq!(
                    layers(owner, MediaLoadState::Playing, song).cue,
                    expected,
                    "{owner:?} song={song}"
                );
            }
        }
    }

    #[test]
    fn lyrics_show_on_the_canvas_only() {
        for owner in OWNERS {
            assert_eq!(
                layers(owner, MediaLoadState::Playing, true).lyrics,
                matches!(owner, CanvasOwner::Player | CanvasOwner::MiniPlayer),
                "{owner:?}"
            );
            assert!(!layers(owner, MediaLoadState::Playing, false).lyrics);
        }
    }

    #[test]
    fn loading_shows_only_for_media_being_opened() {
        assert_eq!(
            layers(CanvasOwner::Player, MediaLoadState::Loading, false).cue,
            Some(CanvasCue::Loading)
        );
        let idle = project(CanvasInputs {
            owner: CanvasOwner::Player,
            has_media: false,
            song: false,
            load_state: MediaLoadState::Loading,
            paused: false,
            buffering: false,
        });
        assert_eq!(idle.cue, None);
    }

    #[test]
    fn a_wait_for_the_network_shows_over_the_media_that_plays() {
        let cue = |owner, load_state, paused| {
            project(CanvasInputs {
                owner,
                has_media: true,
                song: false,
                load_state,
                paused,
                buffering: true,
            })
        };
        for (owner, expected) in [
            (CanvasOwner::Player, Some(CanvasCue::Buffering)),
            (CanvasOwner::MiniPlayer, Some(CanvasCue::Buffering)),
            (CanvasOwner::MusicPage, Some(CanvasCue::Buffering)),
            (CanvasOwner::BrowsePage, None),
        ] {
            let layers = cue(owner, MediaLoadState::Playing, false);
            assert_eq!(layers.cue, expected, "{owner:?}");
            assert!(!layers.cue_blocks_canvas, "a press still pauses the film");
        }
        for (load_state, paused, expected) in [
            (MediaLoadState::Playing, true, Some(CanvasCue::Paused)),
            (MediaLoadState::Loading, false, Some(CanvasCue::Loading)),
            (MediaLoadState::Failed, false, Some(CanvasCue::Failed)),
            (MediaLoadState::Idle, false, None),
        ] {
            assert_eq!(
                cue(CanvasOwner::Player, load_state, paused).cue,
                expected,
                "{load_state:?} paused={paused}"
            );
        }
    }
}
