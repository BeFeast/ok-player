//! The Jellyfin titles of the queue that came back from the last start (#1476). The account is
//! asked for them once it is signed in, in turn with its other requests, and nothing waits
//! for the server.

use super::*;
use crate::queue_resume::{self, Chosen, Waits};
use okp_session::queue_handoff::JellyfinRows;

/// How long a content policy that did not get through waits, while a film needs it.
const POLICY_RETRY: Duration = Duration::from_secs(30);

/// How often in a row the albums of the Music page are asked for in vain.
const ALBUM_TRIES: u32 = 6;

impl LibrarySurface {
    /// Ask the signed-in account for the titles that wait for it. `chosen` is the one the
    /// viewer asked for.
    pub(crate) fn resume_queue(&self, chosen: Option<Chosen>) {
        let user = self.model.borrow().user.clone();
        let Some(user) = user.filter(|_| !self.state.borrow().private_session) else {
            return;
        };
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

    /// The private session is over, and so is what the policy asked for in it would end.
    pub(super) fn leave_private_policy(&self) {
        if self.private_policy.get() && self.is_signed_in() && self.takes_a_policy() {
            self.resume_queue(None);
        }
    }

    /// A film plays, and the core keeps no place of it until a policy gets through.
    pub(super) fn retry_policy(&self, open: Option<&str>) {
        // One that was paused through a private session is not followed while the core has no policy.
        let film = open.is_some_and(|open| {
            self.playing_item(open).is_some() && okp_core::jellyfin::keeps_place(open)
        });
        let film = film || self.viewing.followed().is_some();
        let due = |at: Instant| {
            if film {
                at.elapsed() >= POLICY_RETRY
            } else {
                // Nothing at all is listed without it, so this goes on, at the longest pause.
                self.albums_failed.get().is_some() && at.elapsed() >= self.albums_pause()
            }
        };
        if self.policy_sent.get().is_none()
            && self.policy_failed.get().is_some_and(due)
            // Also in a private session, which lists nothing without its own policy either.
            && self.policy_owed.get()
            && self.is_signed_in()
            && self.takes_a_policy()
            && !self.costs_a_place(open)
            // The page that the viewer waits for would never arrive.
            && self.pages_asked.get() == 0
        {
            self.renew_policy();
        }
    }

    /// A film of before the private session is on screen. The client forgets it with a policy that
    /// is sent in the session, and its place would not be kept after it.
    fn costs_a_place(&self, open: Option<&str>) -> bool {
        self.state.borrow().private_session
            && open.is_some_and(|open| {
                self.playing_item(open).is_some() && okp_core::jellyfin::keeps_place(open)
            })
    }

    /// The Music page has no albums, or not all of them, because the server did not answer.
    pub(super) fn retry_albums(&self, open: Option<&str>) {
        if self.albums_failed.get().is_none_or(|at| !self.albums_are_due(at))
            || !self.is_signed_in()
            || self.policy_owed.get()
            // It would take the place of the page that the viewer waits for.
            || self.pages_asked.get() > 0
        {
            return;
        }
        if self.albums_denied.get() {
            // The client gives no folder away until it has a policy again.
            if self.takes_a_policy() && !self.costs_a_place(open) {
                self.renew_policy();
            }
            return;
        }
        let missing = self.albums_missing.take();
        if missing.is_empty() {
            self.fetch_music_albums_for_shell();
            return;
        }
        self.albums_failed.set(None);
        for root in missing {
            self.fetch_music_album_page(root, 0);
        }
    }

    /// Each try waits twice as long as the one before it, and after a few of them nobody asks until
    /// the viewer opens the Library. A policy for a folder that was refused goes at once at first:
    /// nothing opens without it.
    fn albums_are_due(&self, failed: Instant) -> bool {
        self.albums_tries.get() < ALBUM_TRIES && failed.elapsed() >= self.albums_pause()
    }

    fn albums_pause(&self) -> Duration {
        match self.albums_tries.get() {
            0 | 1 if self.albums_denied.get() => Duration::ZERO,
            0 => POLICY_RETRY,
            tries => POLICY_RETRY * 2_u32.pow(tries.min(ALBUM_TRIES) - 1),
        }
    }

    /// The same content policy once more. The folder that is open stays open.
    fn renew_policy(&self) {
        let user = self.model.borrow().user.clone();
        if let Some(user) = user {
            self.private_policy.set(false);
            self.apply_visibility_mode(user, false, true);
            self.epoch.set(self.epoch.get() + 1);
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
