//! The subtitles of a YouTube video in the subtitle menu of a shell.
//!
//! A shell shows [`YoutubeCaptions::offers`] below the tracks that the engine has. The one that the viewer
//! chooses is read on a thread, and [`YoutubeCaptions::poll`] gives its file, which the shell adds as any
//! other subtitle file. Nothing is read before that, and nothing is written down but that file, which
//! goes with the video.

use std::path::PathBuf;
use std::sync::{Arc, mpsc};

use okp_core::youtube_captions::{self, Caption, CaptionFile};
use serde::{Deserialize, Serialize};

type Answer = Result<CaptionFile, &'static str>;

/// A row of the subtitle menu that is no track of the engine yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptionOffer {
    pub language: String,
    /// Recognized by YouTube from the sound.
    pub automatic: bool,
    pub label: String,
    pub state: CaptionState,
    /// Why it failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptionState {
    Offered,
    /// The viewer chose it, and its text is on the way. The subtitles that were on stay until then.
    Loading,
    /// Its text did not come. It can be chosen again.
    Failed,
}

#[derive(Default)]
pub struct YoutubeCaptions {
    /// The page that is open.
    page: Option<String>,
    /// What the viewer waits for.
    wanted: Option<(Caption, mpsc::Receiver<Answer>)>,
    /// libmpv and the search in the text read them again.
    files: Vec<CaptionFile>,
    /// Those whose text did not come, and why.
    failed: Vec<(Caption, &'static str)>,
    /// The list is on its way.
    asked: bool,
    /// Called when there is something to [`Self::poll`], for a shell that does not ask by itself.
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl std::fmt::Debug for YoutubeCaptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YoutubeCaptions")
            .field("wanted", &self.wanted.as_ref().map(|(caption, _)| caption))
            .field("files", &self.files.len())
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl YoutubeCaptions {
    #[must_use]
    pub fn with_waker(waker: Arc<dyn Fn() + Send + Sync>) -> Self {
        Self {
            waker: Some(waker),
            ..Self::default()
        }
    }

    /// `page` is open now, or nothing that has captions. A page that opens once more keeps its files.
    pub fn follow(&mut self, page: Option<&str>) {
        if self.page.as_deref() != page {
            *self = Self {
                page: page.map(str::to_owned),
                waker: self.waker.take(),
                ..Self::default()
            };
        }
    }

    /// The video plays from a copy, and nobody has asked YouTube for it yet. A private session does not.
    pub fn look_up(&mut self) {
        let page = self.page.as_ref().filter(|_| !self.asked);
        if let Some(page) = page.filter(|page| youtube_captions::known(page).is_none()) {
            let (page, waker) = (page.clone(), self.waker.clone());
            self.asked = true;
            let _ = std::thread::Builder::new()
                .name("okp-youtube-captions".to_owned())
                .spawn(move || {
                    youtube_captions::look_up(&page);
                    if let Some(wake) = waker {
                        wake();
                    }
                });
        }
    }

    fn known(&self) -> Vec<Caption> {
        let page = self.page.as_deref();
        page.and_then(youtube_captions::known).unwrap_or_default()
    }

    /// What can be chosen and is no track of the engine yet. `has`: the title and language of a track.
    #[must_use]
    pub fn offers(&self, has: impl Fn(&str, &str) -> bool) -> Vec<CaptionOffer> {
        let all = self.known().into_iter();
        let offers = all.filter(|it| !has(it.title(), &it.language));
        offers
            .map(|caption| {
                let wanted = self.wanted.as_ref();
                let loading = wanted.is_some_and(|(wanted, _)| wanted.is(&caption));
                let failed = self.failed.iter().find(|(it, _)| it.is(&caption));
                CaptionOffer {
                    label: caption.label(),
                    state: match failed {
                        _ if loading => CaptionState::Loading,
                        Some(_) => CaptionState::Failed,
                        None => CaptionState::Offered,
                    },
                    message: failed
                        .filter(|_| !loading)
                        .map(|(_, reason)| (*reason).to_owned()),
                    automatic: caption.automatic,
                    language: caption.language,
                }
            })
            .collect()
    }

    /// The viewer chose one of [`Self::offers`], maybe in a `private` session. False when it is none.
    pub fn choose(&mut self, language: &str, automatic: bool, private: bool) -> bool {
        self.choose_with(language, automatic, move |page, caption| {
            youtube_captions::read(page, caption, private)
        })
    }

    fn choose_with(
        &mut self,
        language: &str,
        automatic: bool,
        read: impl FnOnce(&str, &Caption) -> Answer + Send + 'static,
    ) -> bool {
        let mut known = self.known().into_iter();
        let chosen = known.find(|it| (it.language.as_str(), it.automatic) == (language, automatic));
        let (Some(page), Some(caption)) = (self.page.clone(), chosen) else {
            return false;
        };
        self.failed.retain(|(it, _)| !it.is(&caption));
        let (answer, answers) = mpsc::channel();
        self.wanted = Some((caption.clone(), answers));
        let waker = self.waker.clone();
        let _ = std::thread::Builder::new()
            .name("okp-youtube-caption".to_owned())
            .spawn(move || {
                let _ = answer.send(read(&page, &caption));
                if let Some(wake) = waker {
                    wake();
                }
            });
        true
    }

    /// The viewer chose something else meanwhile.
    pub fn forget(&mut self) {
        self.wanted = None;
    }

    /// The file of the chosen caption, once, or why there is none.
    pub fn poll(&mut self) -> Option<Result<PathBuf, &'static str>> {
        let (_, answers) = self.wanted.as_ref()?;
        let answer = match answers.try_recv() {
            Ok(answer) => answer,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("The subtitles could not be read."),
        };
        let (caption, _) = self.wanted.take()?;
        Some(match answer {
            Ok(file) => {
                let path = file.path().to_owned();
                self.files.push(file);
                Ok(path)
            }
            Err(reason) => {
                self.failed.push((caption, reason));
                Err(reason)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    const PAGE: &str = "https://www.youtube.com/watch?v=ses00000001";

    fn known_page() -> YoutubeCaptions {
        let address = |of: &str| format!("https://www.youtube.com/api/timedtext?{of}");
        youtube_captions::remember_for_tests(
            PAGE,
            &[
                ("ru", true, &address("lang=ru")),
                ("he", false, &address("lang=iw")),
            ],
        );
        let mut captions = YoutubeCaptions::default();
        captions.follow(Some(PAGE));
        captions
    }

    fn answer(captions: &mut YoutubeCaptions) -> Result<PathBuf, &'static str> {
        let since = Instant::now();
        loop {
            if let Some(answer) = captions.poll() {
                return answer;
            }
            assert!(since.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn labels(offers: &[CaptionOffer]) -> Vec<(&str, CaptionState)> {
        let offers = offers.iter();
        offers.map(|it| (it.label.as_str(), it.state)).collect()
    }

    #[test]
    fn a_chosen_caption_becomes_a_file_that_goes_with_the_video() {
        use CaptionState::{Loading, Offered};
        let (hebrew, russian) = ("עברית · YouTube", "Русский · YouTube, automatic");
        let mut captions = known_page();
        let none = |_: &str, _: &str| false;
        assert_eq!(
            labels(&captions.offers(none)),
            [(hebrew, Offered), (russian, Offered)]
        );
        assert!(captions.poll().is_none(), "nothing is read by itself");
        assert!(
            !captions.choose_with("ru", false, |_, _| unreachable!()),
            "nobody wrote one"
        );

        assert!(captions.choose_with("ru", true, |page, caption| {
            assert_eq!(page, PAGE);
            Ok(youtube_captions::file_for_tests(caption, "1\n"))
        }));
        assert_eq!(
            labels(&captions.offers(none)),
            [(hebrew, Offered), (russian, Loading)]
        );
        let path = answer(&mut captions).unwrap();
        assert!(captions.poll().is_none(), "it comes once");
        // It is a track now, and the other one is still offered.
        let track = youtube_captions::named(&path).unwrap();
        let has = |title: &str, language: &str| (title, language) == (track.0, track.1.as_str());
        assert_eq!(labels(&captions.offers(has)), [(hebrew, Offered)]);

        captions.follow(Some(PAGE));
        assert!(path.exists(), "the same page once more");
        captions.follow(None);
        assert!(!path.exists());
        assert!(captions.offers(none).is_empty());
    }

    #[test]
    fn one_that_did_not_come_says_so_and_can_be_chosen_again() {
        let none = |_: &str, _: &str| false;
        let woken = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = Arc::clone(&woken);
        let mut captions = YoutubeCaptions {
            waker: Some(Arc::new(move || {
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })),
            ..known_page()
        };
        assert!(captions.choose_with("he", false, |_, _| Err("no")));
        assert_eq!(answer(&mut captions), Err("no"));
        let offer = captions.offers(none).remove(0);
        assert_eq!(
            (offer.state, offer.message.as_deref()),
            (CaptionState::Failed, Some("no"))
        );
        assert!(captions.choose_with("he", false, |_, caption| {
            Ok(youtube_captions::file_for_tests(caption, "1\n"))
        }));
        let offer = captions.offers(none).remove(0);
        assert_eq!((offer.state, offer.message), (CaptionState::Loading, None));
        answer(&mut captions).unwrap();
        assert!(captions.failed.is_empty());
        let since = Instant::now();
        while woken.load(std::sync::atomic::Ordering::SeqCst) < 2 {
            assert!(since.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn what_comes_after_another_choice_or_another_video_is_dropped() {
        for other_video in [false, true] {
            let mut captions = known_page();
            let (go, wait) = mpsc::channel::<()>();
            let (told, written) = mpsc::channel();
            captions.choose_with("he", false, move |_, caption| {
                wait.recv().unwrap();
                let file = youtube_captions::file_for_tests(caption, "1\n");
                told.send(file.path().to_owned()).unwrap();
                Ok(file)
            });
            match other_video {
                true => captions.follow(Some("https://www.youtube.com/watch?v=ses00000002")),
                false => captions.forget(),
            }
            go.send(()).unwrap();
            let path = written.recv().unwrap();
            let since = Instant::now();
            while path.exists() {
                assert!(since.elapsed() < Duration::from_secs(20), "its file stays");
                std::thread::sleep(Duration::from_millis(5));
            }
            assert!(captions.poll().is_none());
        }
    }
}
