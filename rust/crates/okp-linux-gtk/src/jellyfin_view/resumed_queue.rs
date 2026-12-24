//! The Jellyfin titles of the queue that came back from the last start (#1476). The account is
//! asked for them once it is signed in, in turn with its other requests, and nothing waits
//! for the server.

use super::*;
use crate::queue_resume::{self, Chosen, Waits};
use okp_session::queue_handoff::JellyfinRows;

impl LibrarySurface {
    /// Ask the signed-in account for the titles that wait for it. `chosen` is the one the
    /// viewer asked for.
    pub(crate) fn resume_queue(&self, chosen: Option<Chosen>) {
        let user = self.model.borrow().user.clone();
        let Some(user) = user.filter(|_| !self.state.borrow().private_session) else {
            return;
        };
        if (self.private_policy.get() || self.policy_owed.get()) && self.takes_a_policy() {
            self.private_policy.set(false);
            self.policy_owed.set(false);
            // Signed in during a private session. What follows comes back here.
            *self.chosen_title.borrow_mut() = chosen;
            self.epoch.set(self.epoch.get() + 1);
            self.apply_visibility_mode(user, false, true);
            return;
        }
        let chosen = chosen.or(self.chosen_title.take());
        let asked = {
            let state = self.state.borrow();
            if chosen.is_none() && queue_resume::has_opened(&state) {
                drop(state);
                let stream = self.state.borrow().current_url.clone();
                self.open_answered(stream);
                return;
            }
            let profile = self.playlist_profile.borrow();
            state.queue_resume.jellyfin_rows_since(
                state.playlist.list(),
                profile.as_deref(),
                &self.earlier_profiles.borrow(),
            )
        };
        if asked.is_empty() {
            self.say_why(&Waits::OtherAccount, chosen.is_some());
            return;
        }
        self.say_why(&Waits::Connecting, chosen.is_some());
        self.ask_for(asked, chosen);
    }

    /// Whether a new policy would end nothing that plays. A song that began in the private
    /// session would end with that policy, which is applied when the song is over.
    fn takes_a_policy(&self) -> bool {
        let state = self.state.borrow();
        let plays = state
            .current_url
            .as_deref()
            .is_some_and(okp_core::jellyfin::is_direct_play);
        !plays || queue_resume::title_waits(&state)
    }

    /// Whether [`Self::resume_queue`] would send a policy that did not get through.
    pub(super) fn sends_owed_policy(&self) -> bool {
        self.policy_owed.get()
            && self.is_signed_in()
            && !self.state.borrow().private_session
            && self.takes_a_policy()
    }

    /// A title whose address came during a private session did not load then.
    fn open_answered(&self, stream: Option<String>) {
        let failed = self.state.borrow().media_load_state == network_media::MediaLoadState::Failed;
        if let Some(stream) = stream.filter(|_| failed) {
            queue_resume::retry(&self.state, &stream);
        }
    }

    fn ask_for(&self, asked: JellyfinRows, chosen: Option<Chosen>) {
        let turn = self.resume_turn.get() + 1;
        self.resume_turn.set(turn);
        self.send(asked.request(), move |me, reply| {
            if me.resume_turn.get() != turn {
                return;
            }
            let streams: Option<Vec<String>> = reply["playlistStreams"].as_array().map(|rows| {
                let rows = rows.iter().filter_map(Value::as_str);
                rows.map(str::to_owned).collect()
            });
            let Some(streams) = streams else {
                // One title that the account may not see refuses them all.
                let current = me.state.borrow().playlist.list().current().cloned();
                if let Some(one) = current.and_then(|row| asked.only(&row)) {
                    me.ask_for(one, chosen);
                    return;
                }
                me.say_why(&refused(&reply), chosen.is_some());
                return;
            };
            if !asked.still_in(me.state.borrow().playlist.list()) {
                return; // something else was opened
            }
            let activate = json!({"action":"activateplaylist","batch":reply["playlistBatch"]});
            me.send(activate, move |me, reply| {
                if me.resume_turn.get() != turn {
                    return;
                }
                if reply["error"].is_string() {
                    me.say_why(&refused(&reply), chosen.is_some());
                    return;
                }
                let asked_for = chosen.is_some();
                let Some(stream) = queue_resume::answered(&me.state, &asked, streams, chosen)
                else {
                    return;
                };
                if !asked_for {
                    me.show_toast("Your Jellyfin title is back, paused where you stopped.");
                }
                if let Some((_, item, _)) = okp_core::jellyfin::resume_pin(&stream) {
                    me.note_playing(&stream, &item.simple().to_string(), None);
                }
            });
        });
    }

    /// The viewer chose a title that waits, or pressed Retry.
    pub(crate) fn retry_queue(&self, chosen: Chosen) {
        if self.state.borrow().private_session {
            self.show_toast("End the private session to open this Jellyfin title.");
        } else if self.is_signed_in() {
            self.resume_queue(Some(chosen));
        } else if Self::has_saved_session() {
            *self.chosen_title.borrow_mut() = Some(chosen);
            self.say_why(&Waits::Connecting, true);
            self.auto_restore_and_fetch_home_movies();
        } else {
            self.say_why(&Waits::SignIn, true);
        }
    }

    /// A title in front waits from now on: ask for it, or say what it waits for.
    pub(crate) fn queue_waits(&self) {
        if self.is_signed_in() {
            self.resume_queue(None);
        } else if self.silent_restoring.get() {
            self.say_why(&Waits::Connecting, false);
        } else if Self::has_saved_session() {
            self.say_why(&refused(&Value::Null), false);
        }
    }

    /// The private session is over, and so is what played from the account in it.
    pub(super) fn leave_private_policy(&self, open: Option<&str>) {
        let plays = open.is_some_and(okp_core::jellyfin::is_direct_play);
        if self.private_policy.get() && !plays && self.is_signed_in() {
            self.resume_queue(None);
        }
    }

    /// The film or episode behind `stream`, whichever address it has now.
    pub(super) fn film_of(&self, stream: &str) -> Option<String> {
        // In a private session the client does not say what its addresses are.
        self.playing_item(stream)
            .map(|id| film_key(&id))
            .or_else(|| {
                okp_core::jellyfin::resume_pin(stream).map(|(_, item, _)| item.simple().to_string())
            })
    }

    /// Whether the place in `stream` may be kept: not that of a private session, and not one
    /// the viewer has cleared.
    pub(super) fn may_follow(&self, stream: &str) -> bool {
        self.film_of(stream).is_none_or(|film| {
            !self.private_films.borrow().contains(&film)
                && !self.cleared_films.borrow().contains(&film)
        })
    }

    /// What plays in a private session is not followed after it either.
    pub(super) fn note_private(&self, open: Option<&str>, playhead: Option<Playhead>) {
        if playhead.is_some_and(|playhead| playhead.playing)
            && let Some(film) = open.and_then(|stream| self.film_of(stream))
        {
            self.private_films.borrow_mut().insert(film);
        }
    }

    /// The viewer opened this row of Up Next: whatever it was before, it begins anew.
    pub(crate) fn opened_by_viewer(&self, stream: &str) {
        if let Some(film) = self.film_of(stream) {
            self.private_films.borrow_mut().remove(&film);
        }
    }

    /// A film of a restored queue plays: its place is kept like that of any other film, from
    /// the moment it plays and not while it is only shown.
    pub(super) fn follow_restored(&self, open: Option<&str>, playhead: Option<Playhead>) {
        let (Some(stream), Some(playhead)) = (open, playhead) else {
            return;
        };
        if playhead.playing
            && playhead.position < playhead.duration - 1.0
            && okp_core::jellyfin::is_saved_playlist_stream(stream)
            && !self.viewing.follows(stream)
            && !self.viewing.has_refused(stream)
            && self.may_follow(stream)
        {
            self.viewing
                .watch(self.client(), stream, false, self.viewing_writable.get());
        }
    }

    /// The core applies a content policy now, and `profile` names whose titles it opens.
    pub(super) fn policy_applied(&self, profile: Option<&str>, private: bool) {
        self.private_policy.set(private);
        self.policy_owed.set(false);
        let before = self.playlist_profile.replace(profile.map(str::to_owned));
        self.earlier_profiles.borrow_mut().extend(before);
    }

    /// Before a saved sign-in is restored. The client that got no policy is dropped here
    /// only: signing it out would end the saved sign-in.
    pub(super) fn renew_client(&self) {
        if self.unusable_client.take() {
            self.client.take();
        }
    }

    /// A sign-in ended with `reply`, or the viewer signed out when it is null.
    pub(super) fn queue_still_waits(&self, reply: &Value) {
        if reply["user"].is_string() {
            return; // it goes on
        }
        let why = if reply["error"].is_string() && reply["expired"] != true {
            refused(reply)
        } else {
            Waits::SignIn
        };
        self.say_why(&why, false);
    }

    fn say_why(&self, why: &Waits, aloud: bool) {
        queue_resume::say(&self.state, why);
        if aloud {
            self.show_toast(&why.text());
        }
    }
}

fn refused(reply: &Value) -> Waits {
    let reason = reply["error"].as_str();
    Waits::Refused(reason.unwrap_or("Jellyfin did not answer.").to_owned())
}

/// An item of the server as this module compares it.
pub(super) fn film_key(id: &str) -> String {
    id.replace('-', "").to_ascii_lowercase()
}
