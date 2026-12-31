//! AV1 in the place of H.264 for the open YouTube video (#797).
//!
//! The player takes H.264, which every computer decodes with little work. For a few videos
//! YouTube's H.264 file has its frames at the wrong time, while the AV1 one is right. So the viewer
//! can change to it: the page is loaded again at the same place, as after a stream that broke off,
//! and all that was chosen for the video stays. The choice belongs to this one video.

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
}

/// The open page has the same picture in both.
#[derive(Debug)]
struct Offer {
    page: String,
    height: Option<u64>,
    on: bool,
    /// Where it was loaded from, for a load that shows nothing.
    from: Option<f64>,
}

impl Av1Choice {
    #[cfg(test)]
    pub(crate) fn offered(page: &str) -> Self {
        Self {
            offer: Some(Offer {
                page: page.to_owned(),
                height: Some(1080),
                on: false,
                from: None,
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
    Some((format!("{height}AV1 (needs a faster computer)"), offer.on))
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

/// Whether the viewer has chosen AV1 for `page`, now or when it was open before.
pub(crate) fn wanted(state: &PlayerState, page: &str) -> bool {
    if state.av1.refused.as_deref() == Some(page) {
        return false;
    }
    let now = (state.current_url.as_deref() == Some(page))
        .then(|| state.choices.av1())
        .flatten();
    now.or_else(|| {
        let source = PlaylistItem::Url(page.to_owned());
        state.history.repeat_choices(&source)?.av1
    })
    .unwrap_or(false)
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
    let on = offered.is_some() && wants_av1 && completion.choose_av1();
    state.av1.offer = offered.map(|height| Offer {
        page,
        height,
        on,
        from,
    });
    if wants_av1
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
    player.av1 = Av1Choice {
        offer: None,
        refused: Some(page.clone()),
        untold: true,
        unavailable_told: true,
    };
    crate::playlist_ops::reopen_url_from(&mut player, page, from);
    true
}
