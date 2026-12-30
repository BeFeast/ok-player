//! What was sent to Scribe comes back by itself: the core remembers the job of a video, and
//! its text joins the video when it is ready, also after the window or the player was closed.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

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
    /// The video that is open, and whether its text has been looked for and added.
    page: Option<String>,
    looked: bool,
    pub(super) added: bool,
}

impl Jobs {
    /// The video that is open now. A video that is opened again gets its text again.
    fn open(&mut self, page: Option<String>) {
        if self.page != page {
            self.page = page;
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

/// Ask Scribe about every remembered job that it lets us ask about.
async fn follow(state: &Rc<RefCell<PlayerState>>, directory: &Path) {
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
    let mut state = state.borrow_mut();
    let jobs = &mut state.scribe_send.jobs;
    if let Some(waiting) = reply["waiting"].as_u64() {
        jobs.waiting = waiting > 0;
    }
    jobs.looked = false;
}

/// Add the text of the open video, once for each time it is opened.
async fn offer(state: &Rc<RefCell<PlayerState>>, directory: &Path) {
    let page = {
        let mut state = state.borrow_mut();
        let page = open_page(&state);
        let jobs = &mut state.scribe_send.jobs;
        jobs.open(page.clone());
        if jobs.looked || jobs.added {
            return;
        }
        jobs.looked = true;
        page
    };
    let Some(page) = page else {
        return;
    };
    let found = ask(state, directory, json!({"action": "of", "video": page})).await;
    let Some(path) = found["path"].as_str() else {
        return;
    };
    // The core took a moment. Meanwhile the viewer may have gone on.
    if open_page(&state.borrow()).as_ref() != Some(&page) || state.borrow().scribe_send.jobs.added {
        return;
    }
    let added = load_subtitle_path(state, PathBuf::from(path));
    let jobs = &mut state.borrow_mut().scribe_send.jobs;
    jobs.added = added;
    // The player may not have the video yet: look again.
    jobs.looked = added;
}

/// Follow the jobs in `directory` as long as the player runs.
pub(crate) fn connect_scribe_jobs(state: &Rc<RefCell<PlayerState>>, directory: PathBuf) {
    state.borrow_mut().scribe_send.jobs.waiting = true;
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
                    follow(&state, &directory).await;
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
        jobs.open(Some("a".to_owned()));
        (jobs.looked, jobs.added) = (true, true);
        jobs.open(Some("a".to_owned()));
        assert!(jobs.added, "the same playback");
        jobs.open(None);
        jobs.open(Some("a".to_owned()));
        assert!(!jobs.looked && !jobs.added);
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
