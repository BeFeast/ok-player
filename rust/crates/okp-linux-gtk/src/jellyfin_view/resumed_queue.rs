//! The Jellyfin titles of the queue that came back from the last start (#1476). The account is
//! asked for them once it is signed in, in turn with its other requests, and nothing waits
//! for the server.

use super::*;
use crate::queue_resume::{self, Chosen, Waits};
use okp_session::queue_handoff::JellyfinRows;

/// How long a content policy that did not get through waits, while a film needs it.
const POLICY_RETRY: Duration = Duration::from_secs(30);

impl LibrarySurface {
    /// Ask the signed-in account for the titles that wait for it. `chosen` is the one the
    /// viewer asked for.
    pub(crate) fn resume_queue(&self, chosen: Option<Chosen>) {
        let user = self.model.borrow().user.clone();
        let Some(user) = user.filter(|_| !self.state.borrow().private_session) else {
            return;
        };
        // The public policy already in flight will call us again. Starting
        // another one here would invalidate the page chosen in the meantime.
        if self.policy_sent.get() == Some(false) {
            if chosen.is_some() {
                *self.chosen_title.borrow_mut() = chosen;
            }
            return;
        }
        // What the viewer chose goes ahead of what a policy would end.
        if (self.private_policy.get() || self.policy_owed.get())
            && (chosen.is_some() || self.takes_a_policy())
        {
            self.private_policy.set(false);
            self.policy_owed.set(false);
            // Signed in during a private session. What follows comes back here.
            *self.chosen_title.borrow_mut() = chosen;
            self.epoch.set(self.epoch.get() + 1);
            self.apply_visibility_mode(user, false, true);
            return;
        }
        let chosen = self.still_chosen(chosen.or(self.chosen_title.take()));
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
            self.refuse(&Waits::OtherAccount, chosen);
            return;
        }
        self.say_why(&Waits::Connecting, chosen.is_some());
        self.ask_for(asked, chosen);
    }

    /// The viewer opens a film of the library. The policy that is due goes ahead of it, also when
    /// it ends a song: the film takes its place.
    pub(super) fn send_due_policy(&self) {
        let user = self.model.borrow().user.clone();
        let Some(user) = user.filter(|_| !self.state.borrow().private_session) else {
            return;
        };
        if self.private_policy.take()
            || (self.policy_owed.get() && self.policy_sent.get() != Some(false))
        {
            self.epoch.set(self.epoch.get() + 1);
            self.apply_visibility_mode(user, false, true);
        }
    }

    /// Whether a new policy would end nothing that plays or is set aside. A film of the library goes
    /// on. A song that began in the private session would end with that policy, which is applied
    /// when the song is over, or once an album under a film or behind a local song is gone. A film that is on its way to
    /// the screen would not open. Whatever the viewer opens that needs the policy does not wait:
    /// see [`Self::send_due_policy`].
    pub(super) fn takes_a_policy(&self) -> bool {
        use okp_core::jellyfin::{
            awaits_opening, is_direct_play, is_withdrawn_song, outlives_policy,
        };
        let state = self.state.borrow();
        let open = state.current_url.as_deref();
        if self.plays_asked.get() > 0 || open.is_some_and(awaits_opening) {
            return false;
        }
        let ends = open.is_some_and(|open| {
            is_direct_play(open) && !outlives_policy(open) && !is_withdrawn_song(open)
        });
        // A title that waits for the account goes ahead of an album. One of YouTube needs none.
        let waits = open.is_some_and(is_direct_play) && queue_resume::title_waits(&state);
        waits || !(ends || crate::music_lane::holds_library_songs(&state))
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
            let chosen = me.still_chosen(chosen);
            let streams: Option<Vec<String>> = reply["playlistStreams"].as_array().map(|rows| {
                let rows = rows.iter().filter_map(Value::as_str);
                rows.map(str::to_owned).collect()
            });
            let Some(streams) = streams else {
                // One title that the account may not see refuses them all.
                let one = if let Some(chosen) = &chosen {
                    asked.only(chosen.row())
                } else {
                    let state = me.state.borrow();
                    state
                        .playlist
                        .list()
                        .current()
                        .and_then(|row| asked.only(row))
                };
                if let Some(one) = one {
                    me.ask_for(one, chosen);
                    return;
                }
                me.refuse(&refused(&reply), chosen);
                return;
            };
            if !asked.still_in(me.state.borrow().playlist.list()) {
                if let Some(chosen) = &chosen {
                    queue_resume::title_given_up(&mut me.state.borrow_mut(), Some(chosen));
                }
                return; // something else was opened
            }
            let activate = json!({"action":"activateplaylist","batch":reply["playlistBatch"]});
            me.send(activate, move |me, reply| {
                if me.resume_turn.get() != turn {
                    return;
                }
                let chosen = me.still_chosen(chosen);
                if reply["error"].is_string() {
                    me.refuse(&refused(&reply), chosen);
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
                    me.note_playing(&stream, &item.simple().to_string(), None, false);
                }
            });
        });
    }

    /// A film, an album, the way back or Close that was chosen since is the later choice, and then
    /// the title is no more spoken of.
    fn still_chosen(&self, chosen: Option<Chosen>) -> Option<Chosen> {
        chosen.filter(|chosen| chosen.is_last(&self.state.borrow()))
    }

    /// The request is over, and the title that the viewer has `chosen` does not open.
    fn refuse(&self, why: &Waits, chosen: Option<Chosen>) {
        self.say_why(why, chosen.is_some());
        if let Some(chosen) = chosen {
            queue_resume::title_given_up(&mut self.state.borrow_mut(), Some(&chosen));
        }
    }

    /// Whether somebody can be asked for a title that waits: see [`Self::retry_queue`].
    pub(crate) fn can_ask_for_a_title(&self) -> bool {
        !self.state.borrow().private_session && (self.is_signed_in() || Self::has_saved_session())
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

    /// The private session is over, and so is what the policy asked for in it would end.
    pub(super) fn leave_private_policy(&self) {
        if !self.private_policy.get() || !self.is_signed_in() {
            return;
        }
        if self.takes_a_policy() {
            self.resume_queue(None);
        } else {
            self.keep_places_again();
        }
    }

    /// The policy waits, maybe for as long as an album is set aside. What can be continued does
    /// not: the core keeps the places again under the policy that it has, and ends nothing.
    fn keep_places_again(&self) {
        let turn = self.policy_turn.get();
        if self.viewing_writable.get()
            || self.policy_owed.get()
            || self.places_asked.get() == Some(turn)
        {
            return;
        }
        let Some(place) = self.viewing_place() else {
            return;
        };
        self.places_asked.set(Some(turn));
        let request = json!({"action":"keepviewing","viewing":place.config()});
        self.send(request, move |me, reply| {
            if me.policy_turn.get() != turn {
                return; // the policy went out meanwhile, and brings them
            }
            if me.state.borrow().private_session {
                me.places_asked.set(None); // another session: asked again after it
                return;
            }
            let keeps = crate::jellyfin_viewing::keeps_places(&reply, false);
            me.viewing_writable.set(keeps);
            me.load_shelves();
        });
    }

    /// A film plays, and the core keeps no place of it until a policy gets through.
    pub(super) fn retry_policy(&self, open: Option<&str>) {
        // One that was paused through a private session is not followed while the core has no policy.
        let film = open.is_some_and(|open| {
            self.playing_item(open).is_some() && okp_core::jellyfin::keeps_place(open)
        });
        let failed = self.policy_failed.get();
        if self.policy_sent.get().is_none()
            && failed.is_some_and(|at| at.elapsed() >= POLICY_RETRY)
            && (film || self.viewing.followed().is_some() || self.albums_failed.get().is_some())
            && self.sends_owed_policy()
        {
            self.resume_queue(None);
        }
    }

    /// This row of Up Next begins anew, at its place in the history.
    pub(crate) fn item_begins(&self, stream: &str) {
        okp_core::jellyfin::film_begins(stream);
        self.viewing.ask_again(stream);
    }

    /// A film of a restored queue plays: its place is kept like that of any other film, from
    /// the moment it plays and not while it is only shown. So is a film of the library that was
    /// only shown in a private session.
    pub(super) fn follow_restored(&self, open: Option<&str>, playhead: Option<Playhead>) {
        let (Some(stream), Some(playhead)) = (open, playhead) else {
            return;
        };
        if playhead.playing
            && playhead.position < playhead.duration - 1.0
            && (okp_core::jellyfin::is_saved_playlist_stream(stream)
                || self.playing_item(stream).is_some())
            && !self.viewing.follows(stream)
            && !self.viewing.has_refused(stream)
            && okp_core::jellyfin::keeps_place(stream)
        {
            let writable = self.viewing_writable.get();
            if self.private_policy.get() {
                // The policy waits, maybe for as long as an album is set aside. The core knows
                // nothing of this film under the private one.
                self.viewing.is_not_kept(stream);
                return;
            }
            if okp_core::jellyfin::is_saved_playlist_stream(stream) {
                self.viewing.watch(self.client(), stream, false, writable);
            } else {
                self.viewing.watch_again(self.client(), stream, writable);
            }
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
            self.plays_asked.set(0); // nobody hears the answers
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
        // The title that the viewer chose opens after a later sign-in, unless they choose
        // something else.
        let chosen = self.chosen_title.borrow().clone();
        self.say_why(&why, self.still_chosen(chosen).is_some());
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
