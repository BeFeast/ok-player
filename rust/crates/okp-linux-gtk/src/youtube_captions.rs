//! The subtitles that YouTube has for the open video, in the subtitle menu.

use super::*;
use okp_session::youtube_captions::{CaptionOffer, CaptionState};

/// With each poll of the window: follow the open page, and add what the viewer chose once it is there.
pub(crate) fn poll(state: &Rc<RefCell<PlayerState>>) {
    let answer = {
        let mut state = state.borrow_mut();
        let state = &mut *state;
        let page = state
            .current_url
            .as_deref()
            .filter(|url| okp_core::youtube_open::is_youtube_url(url));
        let captions = state.choices.youtube_captions_mut();
        captions.follow(page);
        if state.media_load_state != network_media::MediaLoadState::Playing {
            return;
        }
        // A copy opens without a word from YouTube.
        if state.replay_engine_path.is_some() && !state.private_session {
            captions.look_up();
        }
        captions.poll()
    };
    match answer {
        Some(Ok(file)) => {
            if load_subtitle_path(state, file.clone()) {
                crate::file_choices::caption_added(&mut state.borrow_mut(), &file);
            } else {
                state.borrow_mut().kept_notice = Some("The subtitles could not be added.");
            }
        }
        Some(Err(reason)) => state.borrow_mut().kept_notice = Some(reason),
        None => {}
    }
}

/// The rows below the tracks: what YouTube has and the player has not read yet.
pub(crate) fn append_rows(
    content: &gtk::Box,
    popover: &gtk::Popover,
    tracks: &[Track],
    state: &Rc<RefCell<PlayerState>>,
    status_toast: &Rc<StatusToast>,
) {
    let rows = offers(tracks, &state.borrow());
    for caption in rows {
        let label = caption.label.clone();
        let button = track_button(&row(&caption), false);
        button.set_sensitive(caption.state != CaptionState::Loading);
        button.set_tooltip_text(caption.message.as_deref());
        let (state, popover) = (Rc::clone(state), popover.clone());
        let status_toast = Rc::clone(status_toast);
        button.connect_clicked(move |_| {
            choose(&mut state.borrow_mut(), &caption);
            status_toast.show(&format!("Loading subtitles: {label}"));
            popover.popdown();
        });
        content.append(&button);
    }
}

pub(crate) fn choose(state: &mut PlayerState, caption: &CaptionOffer) {
    crate::playlist_ops::supersede_subtitle_import(state);
    let private = crate::file_choices::in_private(state);
    let captions = state.choices.youtube_captions_mut();
    captions.choose(&caption.language, caption.automatic, private);
}

fn row(caption: &CaptionOffer) -> String {
    let label = &caption.label;
    match caption.state {
        CaptionState::Offered => label.clone(),
        CaptionState::Loading => format!("{label} · loading…"),
        CaptionState::Failed => format!("{label} · did not load, try again"),
    }
}

pub(crate) fn offers(tracks: &[Track], state: &PlayerState) -> Vec<CaptionOffer> {
    let has = |title: &str, language: &str| {
        tracks.iter().any(|track| {
            track.external
                && track.title.as_deref() == Some(title)
                && track.lang.as_deref() == Some(language)
        })
    };
    state.choices.youtube_captions().offers(has)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_offers_what_youtube_has_until_it_is_a_track() {
        let page = "https://www.youtube.com/watch?v=gtk00000001";
        let address = "https://www.youtube.com/api/timedtext?lang=x";
        okp_core::youtube_captions::remember_for_tests(
            page,
            &[("ru", true, address), ("en", false, address)],
        );
        let state = Rc::new(RefCell::new(PlayerState {
            current_url: Some(page.to_owned()),
            ..PlayerState::default()
        }));
        poll(&state);
        let labels = |tracks: &[Track]| -> Vec<_> {
            let offers = offers(tracks, &state.borrow()).into_iter();
            offers.map(|caption| row(&caption)).collect()
        };
        assert_eq!(
            labels(&[]),
            ["English · YouTube", "Русский · YouTube, automatic"]
        );
        let track = Track {
            id: 1,
            kind: TrackKind::Subtitle,
            selected: true,
            external: true,
            external_filename: Some("/tmp/x.srt".to_owned()),
            default: false,
            forced: false,
            hearing_impaired: false,
            visual_impaired: false,
            title: Some("YouTube, automatic".to_owned()),
            lang: Some("ru".to_owned()),
            codec: Some("subrip".to_owned()),
            audio_channels: None,
        };
        // The row reads the same before and after.
        assert_eq!(track_label(&track), "Русский · YouTube, automatic");
        assert_eq!(labels(&[track]), ["English · YouTube"]);

        state.borrow_mut().current_url = Some("https://example.org/film.mp4".to_owned());
        poll(&state);
        assert!(labels(&[]).is_empty());
    }
}
