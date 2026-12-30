//! What was sent to Scribe comes back by itself: the core remembers the job of a video, and
//! its text joins the video when it is ready, also after the window or the player was closed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

use okp_core::scribe_jobs::ScribeJobs;
use okp_core::subtitle_services::jobs_request;

use super::*;

const LOOK: Duration = Duration::from_secs(2);
/// Looks between two questions to Scribe.
const LOOKS: u32 = 5;

#[derive(Default)]
pub(super) struct Jobs {
    /// Tokens of this run, by server. They are never written anywhere.
    pub(super) tokens: HashMap<String, String>,
    /// Something was sent, or may still be on its way from an earlier run.
    pub(super) waiting: bool,
    /// Servers that did not take the token, in small letters.
    denied: std::collections::HashSet<String>,
    directory: Option<PathBuf>,
    /// The video that is open, and whether its text has been looked for and added.
    open: Option<Opening>,
    looked: bool,
    added: bool,
}

/// One opening of a video: its page, and the number of the opening in this run.
type Opening = (String, u64);

impl Jobs {
    /// Something is at the server that this access opens. The token stays as long as the player
    /// runs.
    pub(super) fn follow_with(&mut self, access: &Access) {
        self.waiting = true;
        self.denied.remove(&access.server.to_ascii_lowercase());
        if !access.token.is_empty() {
            self.tokens
                .insert(access.server.clone(), access.token.clone());
        }
    }

    /// Remove the list of sent videos and their texts.
    pub(crate) fn clear(&mut self) -> std::io::Result<()> {
        match &self.directory {
            Some(directory) => ScribeJobs::new(directory).clear(),
            None => Ok(()),
        }
    }

    /// The video that is open now. A video that is opened again gets its text again, also when
    /// nothing else was open in between.
    fn open(&mut self, open: Option<Opening>) {
        if self.open != open {
            self.open = open;
            self.looked = false;
            self.added = false;
        }
    }
}

/// Ask the core, off the main loop. A private session that begins meanwhile stops it.
async fn ask(state: &Rc<RefCell<PlayerState>>, directory: &Path, mut request: Value) -> Value {
    request["private"] = is_private(state).into();
    let directory = directory.to_path_buf();
    let stop = Arc::new(AtomicBool::new(false));
    let (watched, stopped) = (Rc::downgrade(state), Arc::downgrade(&stop));
    glib::spawn_future_local(async move {
        // The answer lets go of the flag.
        while let Some(stop) = stopped.upgrade() {
            if watched.upgrade().is_none_or(|state| is_private(&state)) {
                stop.store(true, Ordering::Release);
                return;
            }
            drop(stop);
            glib::timeout_future(Duration::from_millis(100)).await;
        }
    });
    gtk::gio::spawn_blocking(move || {
        jobs_request(&directory, request.to_string().as_bytes(), &stop)
    })
    .await
    .unwrap_or_default()
}

/// The playing video when its text may be shown: not in a private session, nor what one left.
fn open_page(state: &PlayerState) -> Option<String> {
    let page = current_youtube_page(state)?;
    kept_from_scribe(state, &page).is_none().then_some(page)
}

/// This opening of the video, when its text may be shown.
fn opening(state: &PlayerState) -> Option<Opening> {
    Some((open_page(state)?, state.source_generation))
}

/// Whether the video that is open has got its text in this opening.
pub(super) fn has_text(state: &PlayerState) -> bool {
    let jobs = &state.scribe_send.jobs;
    jobs.added && jobs.open.is_some() && jobs.open == opening(state)
}

/// What the core knows of one video at one server.
pub(super) async fn look(
    state: &Rc<RefCell<PlayerState>>,
    directory: &Path,
    page: &str,
    server: &str,
) -> Value {
    let of = json!({"action": "of", "video": page, "server": server});
    ask(state, directory, of).await
}

/// A server did not take the token. It is not shown to it again.
pub(super) fn deny(state: &mut PlayerState, server: &str) {
    let jobs = &mut state.scribe_send.jobs;
    jobs.tokens
        .retain(|known, _| !known.eq_ignore_ascii_case(server));
    jobs.denied.insert(server.to_ascii_lowercase());
}

/// Whether the token of this server was refused since the last attempt.
pub(super) fn take_denied(state: &Rc<RefCell<PlayerState>>, server: &str) -> bool {
    let denied = &mut state.borrow_mut().scribe_send.jobs.denied;
    denied.remove(&server.to_ascii_lowercase())
}

/// Add a text to the video that is open.
pub(super) fn add(state: &Rc<RefCell<PlayerState>>, text: PathBuf) -> bool {
    let added = load_subtitle_path(state, text);
    let mut state = state.borrow_mut();
    let open = opening(&state);
    let jobs = &mut state.scribe_send.jobs;
    jobs.open(open);
    (jobs.added, jobs.looked) = (added, added);
    added
}

/// Remove what is known of one video, and its text.
pub(super) async fn forget(
    state: &Rc<RefCell<PlayerState>>,
    directory: &Path,
    page: &str,
) -> Result<(), String> {
    let reply = ask(state, directory, json!({"action": "forget", "video": page})).await;
    reply["error"]
        .as_str()
        .map_or(Ok(()), |message| Err(message.to_owned()))
}

/// Ask Scribe about every remembered job that it lets us ask about.
async fn follow(state: &Rc<RefCell<PlayerState>>, directory: &Path, toast: &StatusToast) {
    let route = ScribeRoute::load(directory);
    let ip = match route.clone() {
        Some(route) => gtk::gio::spawn_blocking(move || route.trusted_ip())
            .await
            .unwrap_or_default(),
        None => None,
    };
    if is_private(state) {
        return;
    }
    let tokens = state.borrow().scribe_send.jobs.tokens.clone();
    let request = json!({
        "action": "follow",
        "tokens": tokens,
        "trusted_server": route.map(|route| route.server),
        "trusted_ip": ip.map(|ip| ip.to_string()),
    });
    let reply = ask(state, directory, request).await;
    for server in reply["denied"].as_array().into_iter().flatten() {
        deny(&mut state.borrow_mut(), server.as_str().unwrap_or_default());
    }
    // The window of a video looks at its job itself, and tells it.
    for ended in reply["ended"].as_array().into_iter().flatten() {
        let page = ended["video"].as_str().unwrap_or_default();
        let message = ended["message"].as_str().unwrap_or_default();
        let dialog = state.borrow().scribe_send.dialog(page);
        if dialog.is_none_or(|dialog| !dialog.watching.get()) {
            toast.show(message);
        }
    }
    let mut state = state.borrow_mut();
    let jobs = &mut state.scribe_send.jobs;
    if let Some(waiting) = reply["waiting"].as_u64() {
        jobs.waiting = waiting > 0;
    }
    jobs.looked = false;
}

/// Add the text of the open video, once for each time it is opened.
async fn offer(state: &Rc<RefCell<PlayerState>>, directory: &Path) {
    let open = {
        let mut state = state.borrow_mut();
        let open = opening(&state);
        let jobs = &mut state.scribe_send.jobs;
        jobs.open(open.clone());
        if jobs.looked || jobs.added {
            return;
        }
        jobs.looked = true;
        open
    };
    let Some(open) = open else {
        return;
    };
    let found = ask(state, directory, json!({"action": "of", "video": open.0})).await;
    let Some(path) = found["path"].as_str() else {
        return;
    };
    // The core took a moment. Meanwhile the viewer may have gone on.
    if opening(&state.borrow()).as_ref() != Some(&open) || state.borrow().scribe_send.jobs.added {
        return;
    }
    let added = load_subtitle_path(state, PathBuf::from(path));
    let jobs = &mut state.borrow_mut().scribe_send.jobs;
    jobs.added = added;
    // The player may not have the video yet: look again.
    jobs.looked = added;
}

/// Follow the jobs in `directory` as long as the player runs.
pub(crate) fn connect_scribe_jobs(
    state: &Rc<RefCell<PlayerState>>,
    directory: PathBuf,
    toast: &Rc<StatusToast>,
) {
    {
        let jobs = &mut state.borrow_mut().scribe_send.jobs;
        jobs.waiting = true;
        jobs.directory = Some(directory.clone());
    }
    let toast = Rc::clone(toast);
    let state = Rc::downgrade(state);
    glib::spawn_future_local(async move {
        let mut looks = 0;
        loop {
            {
                let Some(state) = state.upgrade() else {
                    return;
                };
                if looks % LOOKS == 0
                    && !is_private(&state)
                    && state.borrow().scribe_send.jobs.waiting
                {
                    follow(&state, &directory, &toast).await;
                }
                offer(&state, &directory).await;
            }
            looks = looks.wrapping_add(1);
            glib::timeout_future(LOOK).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_that_is_opened_again_gets_its_text_again() {
        let mut jobs = Jobs::default();
        jobs.open(Some(("a".to_owned(), 1)));
        (jobs.looked, jobs.added) = (true, true);
        jobs.open(Some(("a".to_owned(), 1)));
        assert!(jobs.added, "the same playback");
        // Retry, or the same link: nothing else was open in between.
        jobs.open(Some(("a".to_owned(), 2)));
        assert!(!jobs.looked && !jobs.added);
    }

    #[test]
    fn a_text_of_an_earlier_opening_is_not_there_any_more() {
        let mut state = PlayerState {
            current_url: Some("https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_owned()),
            ..PlayerState::default()
        };
        assert!(!has_text(&state));
        let open = opening(&state);
        state.scribe_send.jobs.open(open);
        state.scribe_send.jobs.added = true;
        assert!(has_text(&state));
        state.source_generation += 1;
        assert!(!has_text(&state), "opened again, and not looked at yet");
    }

    #[test]
    fn a_cleared_history_takes_the_sent_videos_and_their_texts_along() {
        const PAGE: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let folder = tempfile::tempdir().unwrap();
        let sent = ScribeJobs::new(folder.path());
        sent.sent(PAGE, "https://scribe.example.test", 5).unwrap();
        sent.finished(&sent.of(PAGE).unwrap(), Ok("1\n")).unwrap();
        let text = sent.text(PAGE).unwrap();
        let mut state = PlayerState::default();
        state.scribe_send.jobs.directory = Some(folder.path().to_owned());
        crate::playback::clear_history_state(&mut state).unwrap();
        assert!(!text.exists());
        assert_eq!(sent.of(PAGE), None);
    }

    #[test]
    fn a_private_session_and_what_it_left_playing_have_no_page_here() {
        const PAGE: &str = "https://www.youtube.com/watch?v=dQw4w9WgXcQ";
        let mut state = PlayerState {
            current_url: Some(PAGE.to_owned()),
            ..PlayerState::default()
        };
        assert_eq!(open_page(&state).as_deref(), Some(PAGE));
        set_private_session(&mut state, true);
        assert_eq!(open_page(&state), None);
        chosen_in_private(&mut state);
        set_private_session(&mut state, false);
        assert_eq!(open_page(&state), None, "it was opened in private");
    }
}
