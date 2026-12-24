//! The Jellyfin titles of the queue that came back from the last start (#1476). The account is
//! asked for them once it is signed in, in turn with its other requests, and nothing waits
//! for the server.

use super::*;
use crate::queue_resume::{self, Chosen, Waits};

impl LibrarySurface {
    /// Ask the signed-in account for the titles that wait for it. `chosen` is the one the
    /// viewer asked for.
    pub(crate) fn resume_queue(&self, chosen: Option<Chosen>) {
        let asked = {
            let state = self.state.borrow();
            if state.private_session || !self.is_signed_in() {
                return;
            }
            let profile = self.playlist_profile.borrow();
            state
                .queue_resume
                .jellyfin_rows(state.playlist.list(), profile.as_deref())
        };
        if asked.is_empty() {
            self.say_why(&Waits::OtherAccount, chosen.is_some());
            return;
        }
        let turn = self.resume_turn.get() + 1;
        self.resume_turn.set(turn);
        self.say_why(&Waits::Connecting, chosen.is_some());
        self.send(asked.request(), move |me, reply| {
            if me.resume_turn.get() != turn {
                return;
            }
            let streams: Option<Vec<String>> = reply["playlistStreams"].as_array().map(|rows| {
                let rows = rows.iter().filter_map(Value::as_str);
                rows.map(str::to_owned).collect()
            });
            let Some(streams) = streams else {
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
