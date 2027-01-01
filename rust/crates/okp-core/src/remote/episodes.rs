//! What is before and after the episode that plays, on a player whose shell does not know it. The
//! library is asked on a thread of its own: a phone asks for the state every second, and no state
//! waits for a server.
use super::catalogue::{RemoteCatalogue, jellyfin_video_id};
use super::{HostState, PlaybackStatus, RemoteHost};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use uuid::Uuid;

/// After a failure.
const PAUSE: Duration = Duration::from_secs(10);

/// An item, and whose library it is in.
#[derive(Clone, Debug, PartialEq)]
struct Watched {
    item: Uuid,
    account: Option<String>,
}

impl Watched {
    fn of(state: &HostState) -> Option<Self> {
        let item = Uuid::try_parse(state.item.as_deref()?).ok()?;
        let current = state.users.iter().find(|user| user.current);
        let account = current.map(|user| user.id.clone());
        Some(Self { item, account })
    }
}

/// The id a phone plays it by, and its season.
pub(super) type Episode = (String, Option<u64>);

struct Show {
    account: Option<String>,
    /// Only the film itself when it is no episode.
    episodes: Vec<Episode>,
}

#[derive(Default)]
struct Kept {
    show: Option<Show>,
    asking: Option<Watched>,
    failed: Option<(Watched, Duration)>,
}

/// The neighbours of what plays, by the ids a phone plays them by.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Around {
    pub(super) previous: Option<String>,
    pub(super) next: Option<String>,
    /// The list of all episodes, when there is another one.
    pub(super) node: Option<String>,
    pub(super) current: String,
}

#[derive(Default)]
pub(super) struct Episodes(Arc<Mutex<Kept>>, Mutex<()>);

fn lock(kept: &Mutex<Kept>) -> MutexGuard<'_, Kept> {
    kept.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Show {
    fn around(&self, watched: &Watched) -> Option<Around> {
        let current = jellyfin_video_id(watched.item);
        if self.account != watched.account {
            return None;
        }
        let at = self.episodes.iter().position(|(id, _)| *id == current)?;
        // Specials stand before the first season. They are in the list, and nobody gets from an
        // episode of a season into them by a step.
        let special = |season: &Option<u64>| *season == Some(0);
        let here = special(&self.episodes[at].1);
        let step = |(id, season): &Episode| (here || !special(season)).then(|| id.clone());
        Some(Around {
            previous: self.episodes[..at].iter().rev().find_map(step),
            next: self.episodes[at + 1..].iter().find_map(step),
            node: (self.episodes.len() > 1)
                .then(|| format!("jellyfin.episodes.{}", watched.item.simple())),
            current,
        })
    }
}

impl Episodes {
    /// Held during a step. Another one waits, and then finds that an episode opens.
    pub(super) fn turn(&self) -> MutexGuard<'_, ()> {
        self.1.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nothing while it is not known.
    pub(super) fn around(&self, state: &HostState) -> Option<Around> {
        let watched = Watched::of(state)?;
        lock(&self.0).show.as_ref()?.around(&watched)
    }

    /// Ask for the show of what plays, unless it is known or asked for.
    pub(super) fn look(
        &self,
        host: &Arc<dyn RemoteHost>,
        catalogue: &Arc<RemoteCatalogue>,
        state: &HostState,
        now: Duration,
    ) {
        // While the film opens it needs the library itself.
        let opens = matches!(state.status, PlaybackStatus::Idle | PlaybackStatus::Opening);
        let Some(watched) = Watched::of(state).filter(|_| !opens) else {
            return;
        };
        {
            let mut kept = lock(&self.0);
            let rests = kept
                .failed
                .as_ref()
                .is_some_and(|(failed, at)| *failed == watched && now.saturating_sub(*at) < PAUSE);
            let known = kept.show.as_ref();
            if rests
                || kept.asking.is_some()
                || known.is_some_and(|show| show.around(&watched).is_some())
            {
                return;
            }
            kept.asking = Some(watched.clone());
        }
        let (kept, host) = (Arc::clone(&self.0), Arc::clone(host));
        let catalogue = Arc::clone(catalogue);
        let ask = move || {
            let asked = Asked { kept, watched, now };
            let account = asked.watched.account.as_deref();
            let found = catalogue.episodes(host.as_ref(), asked.watched.item, account);
            asked.answered(found.ok());
        };
        let thread = std::thread::Builder::new()
            .name("okp-remote-episodes".to_owned())
            .spawn(ask);
        if thread.is_err() {
            lock(&self.0).asking = None;
        }
    }
}

/// A question that is under way. It ends also when its thread panics.
struct Asked {
    kept: Arc<Mutex<Kept>>,
    watched: Watched,
    now: Duration,
}

impl Asked {
    fn answered(&self, found: Option<Vec<Episode>>) {
        let Some(mut episodes) = found else { return };
        let current = jellyfin_video_id(self.watched.item);
        // A film, or an episode that the list leaves out.
        if !episodes.iter().any(|(id, _)| *id == current) {
            episodes = vec![(current, None)];
        }
        lock(&self.kept).show = Some(Show {
            account: self.watched.account.clone(),
            episodes,
        });
    }
}

impl Drop for Asked {
    fn drop(&mut self) {
        let mut kept = lock(&self.kept);
        kept.asking = None;
        let known = kept.show.as_ref();
        kept.failed = known
            .is_none_or(|show| show.around(&self.watched).is_none())
            .then(|| (self.watched.clone(), self.now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn show(episodes: &[(u128, Option<u64>)]) -> Show {
        let id = |&(n, season): &(u128, _)| (jellyfin_video_id(Uuid::from_u128(n)), season);
        Show {
            account: Some("a".into()),
            episodes: episodes.iter().map(id).collect(),
        }
    }

    fn steps(show: &Show, n: u128) -> (Option<u128>, Option<u128>) {
        let watched = Watched {
            item: Uuid::from_u128(n),
            account: Some("a".into()),
        };
        let around = show.around(&watched).unwrap();
        let number = |id: Option<String>| {
            let id = id?.strip_prefix("jellyfin.video.")?.to_owned();
            Some(Uuid::try_parse(&id).unwrap().as_u128())
        };
        (number(around.previous), number(around.next))
    }

    #[test]
    fn a_step_goes_over_the_end_of_a_season_and_not_into_the_specials() {
        let show = show(&[
            (1, Some(0)),
            (2, Some(0)),
            (11, Some(1)),
            (12, Some(1)),
            (3, Some(0)),
            (21, Some(2)),
        ]);
        assert_eq!(steps(&show, 11), (None, Some(12)));
        assert_eq!(steps(&show, 12), (Some(11), Some(21)));
        assert_eq!(steps(&show, 21), (Some(12), None));
        // Out of a special it goes on in the list.
        assert_eq!(steps(&show, 2), (Some(1), Some(11)));
        assert_eq!(steps(&show, 3), (Some(12), Some(21)));
    }

    #[test]
    fn a_show_of_another_account_says_nothing() {
        let show = show(&[(1, Some(1)), (2, Some(1))]);
        for account in [None, Some("b".to_owned())] {
            let item = Uuid::from_u128(1);
            assert_eq!(show.around(&Watched { item, account }), None);
        }
    }
}
