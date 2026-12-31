//! AV1 in the place of H.264 for the open YouTube video (#797).
//!
//! For a few videos YouTube's H.264 file has its frames at the wrong time, up to half a second before the
//! sound, while the AV1 one is right. Nothing in the file tells of it. So where the graphics card decodes
//! AV1, the player takes that by itself, and goes on in H.264 when it does not open, or when the processor
//! has to decode it after all. Every other computer plays H.264, which costs it little.
//!
//! The viewer can change between the two: the page is loaded again at the same place, as after a stream
//! that broke off, and all that was chosen for the video stays. That choice belongs to this one video.

use super::*;
use okp_core::history::Preferences;
use okp_session::url_resolve::ResolveCompletion;

#[derive(Debug, Default)]
pub(crate) struct Av1Choice {
    offer: Option<Offer>,
    /// AV1 did not open for this page. H.264 plays until the video is opened anew.
    refused: Option<String>,
    /// The viewer has not been told of that yet.
    untold: bool,
    /// Resolution retries for this opening share one notice.
    unavailable_told: bool,
    /// For so many polls in a row the processor has decoded it.
    in_software: u8,
}

/// The open page has the same picture in both.
#[derive(Debug)]
struct Offer {
    page: String,
    height: Option<u64>,
    on: bool,
    /// The graphics card decodes it.
    easy: bool,
    /// Where it was loaded from, for a load that shows nothing.
    from: Option<f64>,
    /// The place where the video is to begin. The player forgets it as soon as it has asked for it.
    begins: Option<PendingResume>,
}

impl Av1Choice {
    #[cfg(test)]
    pub(crate) fn offered(page: &str) -> Self {
        Self {
            offer: Some(Offer {
                page: page.to_owned(),
                height: Some(1080),
                on: false,
                easy: false,
                from: None,
                begins: None,
            }),
            ..Self::default()
        }
    }

    fn of(&self, page: Option<&str>) -> Option<&Offer> {
        self.offer
            .as_ref()
            .filter(|offer| Some(offer.page.as_str()) == page)
    }
}

/// The row of the menu, and whether AV1 plays. None when the open video has no such choice.
pub(crate) fn row(state: &PlayerState) -> Option<(String, bool)> {
    let offer = state.av1.of(state.current_url.as_deref())?;
    let height = offer
        .height
        .map_or_else(String::new, |height| format!("{height}p · "));
    let costs = if offer.easy {
        ""
    } else {
        " (needs a faster computer)"
    };
    Some((format!("{height}AV1{costs}"), offer.on))
}

/// The row, if `query` finds it: by its label, or by what it is about.
pub(crate) fn found(state: &PlayerState, query: &str) -> Option<(String, bool)> {
    let query = query.trim().to_lowercase();
    row(state).filter(|(label, _)| {
        label.to_lowercase().contains(&query)
            || ["video codec", "h.264", "h264"]
                .iter()
                .any(|word| word.contains(&query))
    })
}

/// Whether the graphics card decodes AV1, and the player may use that.
fn is_easy(state: &PlayerState) -> bool {
    state.av1_by_itself.unwrap_or_else(|| {
        // The tests have the same answer on each computer.
        !cfg!(test)
            && state
                .hwdec_guard
                .as_ref()
                .is_some_and(HwdecGuard::is_automatic)
            && crate::vaapi_probe::probe().decodes_av1()
    })
}

/// Whether `page` plays in AV1: as the viewer chose for it, or by itself.
fn wanted(state: &PlayerState, page: &str) -> bool {
    state.av1.refused.as_deref() != Some(page)
        && chosen(state, page)
            .unwrap_or_else(|| is_easy(state) && !state.av1_refused.contains(page))
}

/// The viewer has asked for AV1 in this one video. Its saved copy can be of another track.
pub(crate) fn is_chosen(state: &PlayerState, page: &str) -> bool {
    state.av1.refused.as_deref() != Some(page) && chosen(state, page) == Some(true)
}

/// What the viewer has chosen for `page`, now or when it was open before.
fn chosen(state: &PlayerState, page: &str) -> Option<bool> {
    if state.current_url.as_deref() == Some(page) {
        // By the time yt-dlp replies, the source carries its own private mark.
        if let Some(choice) = state.choices.av1() {
            return Some(choice);
        }
        if names_nothing(state) {
            return None;
        }
    }
    saved_for_open(state, page)
}

/// Replay Cache asks before the new open replaces the previous source.
/// Its private mark and temporary track choices belong to that source alone.
pub(crate) fn saved_for_open(state: &PlayerState, page: &str) -> Option<bool> {
    if state.opening_from_private || state.private_session {
        return None;
    }
    let source = PlaylistItem::Url(page.to_owned());
    state.history.repeat_choices(&source)?.av1
}

/// The page has been resolved: take the track that the viewer wants. What to tell them, if AV1
/// was given up.
pub(crate) fn resolved(
    state: &mut PlayerState,
    completion: &mut ResolveCompletion,
) -> Option<String> {
    let (page, from) = (completion.original_url.clone(), completion.resume_from);
    let offered = completion
        .outcome
        .as_ref()
        .ok()
        .filter(|stream| stream.av1.is_some())
        .map(|stream| stream.video_height);
    let wants_av1 = completion.outcome.is_ok() && wanted(state, &page);
    let was_asked = is_chosen(state, &page);
    let on = offered.is_some() && wants_av1 && completion.choose_av1();
    let easy = is_easy(state);
    state.av1.offer = offered.map(|height| Offer {
        page,
        height,
        on,
        easy,
        from,
        begins: state.pending_resume,
    });
    state.av1.in_software = 0;
    if was_asked
        && !on
        && !state.av1.unavailable_told
        && !configured_raw_mpv_options(&state.settings)
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("ytdl-format"))
    {
        state.av1.unavailable_told = true;
        return Some("AV1 is unavailable. Playing in H.264.".to_owned());
    }
    std::mem::take(&mut state.av1.untold).then(|| "AV1 did not open. Playing in H.264.".to_owned())
}

/// A new video is open. What did not work before may work now.
pub(crate) fn opens(state: &mut PlayerState) {
    state.av1 = Av1Choice::default();
}

/// The viewer changes between the two.
pub(crate) fn toggle(state: &Rc<RefCell<PlayerState>>, status_toast: &StatusToast) {
    if let Some(on) = change(&mut state.borrow_mut()) {
        status_toast.show(if on {
            "Changing to AV1 for this video"
        } else {
            "Changing to H.264 for this video"
        });
    }
}

/// Load the open video in the other one. Whether that is AV1, or None when there is no choice.
pub(crate) fn change(player: &mut PlayerState) -> Option<bool> {
    let page = player.current_url.clone()?;
    let on = player.av1.of(Some(&page)).map(|offer| !offer.on)?;
    player.av1 = Av1Choice::default();
    crate::file_choices::chose(
        player,
        Preferences {
            av1: Some(on),
            ..Preferences::default()
        },
    );
    crate::playlist_ops::reopen_url_for_retry(player, page);
    Some(on)
}

/// The engine could not open the stream. When that was AV1, H.264 plays from the same place.
pub(crate) fn give_up(state: &Rc<RefCell<PlayerState>>) -> bool {
    let mut player = state.borrow_mut();
    if player.media_load_state != network_media::MediaLoadState::Loading {
        return false;
    }
    let page = player.current_url.clone();
    let Some((page, from)) = player
        .av1
        .of(page.as_deref())
        .filter(|offer| offer.on)
        .map(|offer| (offer.page.clone(), offer.from))
    else {
        return false;
    };
    refuse(&mut player, &page);
    crate::playlist_ops::reopen_url_from(&mut player, page, from);
    true
}

/// H.264 plays from now on. The viewer is told only when AV1 was their own choice.
fn refuse(player: &mut PlayerState, page: &str) {
    player.av1_refused.insert(page.to_owned());
    player.av1 = Av1Choice {
        untold: is_chosen(player, page),
        refused: Some(page.to_owned()),
        unavailable_told: true,
        ..Av1Choice::default()
    };
}

/// Where the open video is. The engine can still be at the start when it has only just been asked for the
/// place where the video is to begin.
fn place(player: &PlayerState, page: &str) -> Option<f64> {
    let playback = player.mpv.as_ref().map(Mpv::observed_playback_state);
    let position = playback.as_ref().and_then(|playback| playback.time_pos);
    if let Some(position) = position.filter(|position| *position > 1.0) {
        return Some(position);
    }
    let offer = player.av1.of(Some(page))?;
    // As long as the player has not asked for it, it does so when the page is loaded again.
    let begins = offer.begins.filter(|_| player.pending_resume.is_none());
    let begins = begins.and_then(|begins| {
        let key = PlaylistItem::Url(page.to_owned()).history_key();
        match playback.and_then(|playback| playback.duration) {
            Some(duration) => begins.target.seek_position(&key, duration),
            None => Some(begins.target.seconds),
        }
    });
    begins.or(offer.from)
}

/// The engine says with what it decodes. When AV1 that plays by itself has come to the processor, H.264
/// goes on from the same place, and until the player closes no other video begins in AV1 by itself.
pub(crate) fn leaves(player: &mut PlayerState, hwdec: Option<&str>) -> bool {
    // The engine can tell of the video before for a moment.
    const POLLS: u8 = 5;
    let Some(page) = player.current_url.clone() else {
        return false;
    };
    let plays_by_itself = player.av1.of(Some(&page)).is_some_and(|offer| offer.on)
        && player.media_load_state != network_media::MediaLoadState::Loading
        && chosen(player, &page).is_none();
    if !plays_by_itself || hwdec != Some(okp_core::hwdec_policy::HWDEC_OFF) {
        player.av1.in_software = 0;
        return false;
    }
    player.av1.in_software += 1;
    if player.av1.in_software < POLLS {
        return false;
    }
    eprintln!("AV1 is decoded by the processor here. YouTube goes on in H.264.");
    player.av1_by_itself = Some(false);
    let from = place(player, &page);
    refuse(player, &page);
    crate::playlist_ops::reopen_url_from(player, page, from);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_late_private_page_ignores_both_saved_codec_choices() {
        let page = "https://www.youtube.com/watch?v=fixture0797";
        for saved in [true, false] {
            let state = Rc::new(RefCell::new(PlayerState {
                av1_by_itself: Some(!saved),
                ..PlayerState::default()
            }));
            state.borrow_mut().history.record_source_preferences(
                &PlaylistItem::Url(page.to_owned()),
                Preferences {
                    av1: Some(saved),
                    ..Preferences::default()
                },
                false,
            );
            assert_eq!(wanted(&state.borrow(), page), saved);
            assert_eq!(is_chosen(&state.borrow(), page), saved);

            open_from_private(&state, || {
                assert_eq!(
                    saved_for_open(&state.borrow(), page),
                    None,
                    "before Replay Cache"
                );
                assert!(!is_chosen(&state.borrow(), page));
                assert_eq!(wanted(&state.borrow(), page), !saved);
                remember_loaded_url_source(&state, page.to_owned());
            });
            let mut player = state.borrow_mut();
            assert!(!player.private_session && !player.opening_from_private);
            assert!(player.remote.is_unnamed(player.source_generation));
            assert!(!is_chosen(&player, page), "when yt-dlp replies");
            assert_eq!(wanted(&player, page), !saved);
            crate::file_choices::chose(
                &mut player,
                Preferences {
                    av1: Some(saved),
                    ..Preferences::default()
                },
            );
            assert_eq!(is_chosen(&player, page), saved);
            assert_eq!(wanted(&player, page), saved);
        }
    }
}
