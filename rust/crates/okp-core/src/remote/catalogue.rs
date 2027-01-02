//! What a phone can browse: nodes over the player's Jellyfin session and the
//! YouTube manager's read-only client. Ids are opaque to the phone.
use super::episodes::Episode;
use super::http::ApiError;
use super::{PlayMedia, RemoteHost, YoutubeAccount};
use crate::jellyfin::remote::{RemoteFailure, RemoteLibraries, RemotePage, collections_missing};
use crate::jellyfin::{Jellyfin, in_turn, turn_is_over};
use crate::youtube_access::WebCookie;
use crate::youtube_browse::{
    BrowseError, BrowseIdentity, BrowsePage, FeedVideo, YoutubeBrowseClient, is_video_id,
};
use crate::youtube_channel::{AccountChannel, same_sign_in};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// Titles kept for page headings and for what plays now.
const MAX_KNOWN: usize = 4096;
const MAX_QUERY: usize = 200;
/// Letters of a description. Hardly any is as long, so the page of a film shows all of it. A list has
/// dozens of titles, and the phone reads no answer without an end.
const MAX_OVERVIEW: usize = 4000;
const MAX_CURSORS: usize = 256;

/// Pages of photos that are read for one page of a phone.
const MAX_PAGES_WITHOUT_ITEMS: usize = 40;

pub(super) enum Node {
    Top,
    /// The rows of the phone's first screen, in their order.
    Home,
    Continue,
    Next,
    Recent,
    Suggested,
    /// One film library, or the main one.
    Movies(Option<Uuid>),
    Shows,
    Folder {
        root: Uuid,
        parent: Uuid,
    },
    /// All episodes of the show that this one is of.
    Episodes(Uuid),
    Subscriptions,
}

impl Node {
    pub(super) fn parse(text: Option<&str>) -> Option<Self> {
        let Some(text) = text else {
            return Some(Self::Top);
        };
        Some(match text {
            "home" => Self::Home,
            "jellyfin.continue" => Self::Continue,
            "jellyfin.next" => Self::Next,
            "jellyfin.recent" => Self::Recent,
            "jellyfin.suggested" => Self::Suggested,
            "jellyfin.movies" => Self::Movies(None),
            "jellyfin.shows" => Self::Shows,
            "youtube.subscriptions" => Self::Subscriptions,
            _ if text.starts_with("jellyfin.movies.") => {
                let library = text.strip_prefix("jellyfin.movies.")?;
                Self::Movies(Some(Uuid::try_parse(library).ok()?))
            }
            _ if text.starts_with("jellyfin.episodes.") => {
                let item = text.strip_prefix("jellyfin.episodes.")?;
                Self::Episodes(Uuid::try_parse(item).ok()?)
            }
            _ => {
                let (root, parent) = text.strip_prefix("jellyfin.folder.")?.split_once('.')?;
                Self::Folder {
                    root: Uuid::try_parse(root).ok()?,
                    parent: Uuid::try_parse(parent).ok()?,
                }
            }
        })
    }
}

fn folder_id(root: Uuid, parent: Uuid) -> String {
    format!("jellyfin.folder.{}.{}", root.simple(), parent.simple())
}

/// A phone gives up after 20 s, and the window waits for the same client all that time.
const TURN: Duration = Duration::from_secs(16);

fn movies_id(library: Uuid) -> String {
    format!("jellyfin.movies.{}", library.simple())
}

pub(super) fn jellyfin_video_id(item: Uuid) -> String {
    format!("jellyfin.video.{}", item.simple())
}

pub(super) fn youtube_video_id(video: &str) -> String {
    format!("youtube.video.{video}")
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Known {
    pub(super) title: String,
    pub(super) subtitle: Option<String>,
    pub(super) artwork: Option<String>,
}

#[derive(Default)]
struct KnownItems {
    items: HashMap<String, Known>,
    order: VecDeque<String>,
}

/// The cookies of the shell's sign-in, plus the rotations YouTube made during
/// this session. The shell's own store is never written from here.
#[derive(Default)]
struct YoutubeSession {
    supplied: Vec<WebCookie>,
    live: Vec<WebCookie>,
    /// The channel of the account its lists are read as, once YouTube said it.
    /// It lives here only, as long as the sign-in.
    channel: Option<AccountChannel>,
    /// Pages this server offered. YouTube reads a cursor as a request of its
    /// own, and one a phone made up would run with the owner's account.
    offered: VecDeque<String>,
}

pub(super) struct RemoteCatalogue {
    youtube: YoutubeBrowseClient,
    session: Mutex<YoutubeSession>,
    known: Mutex<KnownItems>,
    /// One phone request at a time queues for the Jellyfin client, which the
    /// window needs as well. A burst of posters then cannot shut it out.
    turn: Mutex<()>,
}

pub(super) struct Chosen {
    pub(super) title: String,
    pub(super) media: PlayMedia,
}

impl RemoteCatalogue {
    pub(super) fn new(youtube: YoutubeBrowseClient) -> Self {
        Self {
            youtube,
            session: Mutex::default(),
            known: Mutex::default(),
            turn: Mutex::default(),
        }
    }

    pub(super) fn browse(
        &self,
        host: &dyn RemoteHost,
        node: Node,
        cursor: Option<&str>,
    ) -> Result<Value, ApiError> {
        match node {
            // Signed out or not, every source keeps its folder.
            Node::Top => Ok(self.top(
                &self
                    .jellyfin(host, Jellyfin::remote_libraries)
                    .unwrap_or_default(),
                host.features().youtube,
            )),
            Node::Home => Ok(self.home()),
            Node::Next => {
                let page = self.jellyfin(host, Jellyfin::remote_next)?;
                Ok(self.videos("Next episode", "videos", page))
            }
            Node::Recent => {
                let page = self.jellyfin(host, Jellyfin::remote_recent)?;
                let items = page.rows.iter().filter_map(cover).collect();
                Ok(self.page("Recently added", "posters", items, None))
            }
            Node::Suggested => {
                let (film, page) = self.jellyfin(host, Jellyfin::remote_suggested)?;
                let title = film.map_or_else(
                    || "Suggested".to_owned(),
                    |film| format!("Because you watched {film}"),
                );
                Ok(self.videos(&title, "posters", page))
            }
            Node::Continue => {
                let page = self.jellyfin(host, |client| client.remote_continue())?;
                Ok(self.videos("Continue watching", "list", page))
            }
            Node::Movies(library) => {
                let offset = offset(cursor)?;
                let title = library
                    .and_then(|library| self.known(&movies_id(library)))
                    .map_or_else(|| "Movies".to_owned(), |known| known.title);
                let page = self.jellyfin(host, |client| client.remote_movies(library, offset))?;
                Ok(self.videos(&title, "posters", page))
            }
            Node::Shows => self.shows(host, cursor),
            Node::Folder { root, parent } => {
                let title = self
                    .known(&folder_id(root, parent))
                    .map_or_else(|| "Jellyfin".to_owned(), |known| known.title);
                self.folder(host, &title, root, parent, cursor)
            }
            Node::Episodes(item) => self.show_of(host, item, None),
            Node::Subscriptions if !host.features().youtube => Err(stale()),
            Node::Subscriptions => self.subscriptions(host, cursor),
        }
    }

    /// `account`: whose library it has to be, if that is known.
    fn show_of(
        &self,
        host: &dyn RemoteHost,
        item: Uuid,
        account: Option<&str>,
    ) -> Result<Value, ApiError> {
        let (name, page) = self.jellyfin(host, |client| {
            let open = client.account().map(|open| open.id);
            if account.is_some() && account != open.as_deref() {
                return Err(RemoteFailure::SignedOut); // it changes just now
            }
            client.remote_episodes(item)
        })?;
        let episodes = page.rows.iter().filter_map(|row| {
            let mut episode = video(row, true)?;
            if let Some(season) = row["season"].as_u64() {
                episode["season"] = season.into();
            }
            Some(episode)
        });
        let title = name.as_deref().unwrap_or("Episodes");
        Ok(self.page(title, "videos", episodes.collect(), None))
    }

    /// The same list as ids with their seasons. Empty for what is no episode.
    pub(super) fn episodes(
        &self,
        host: &dyn RemoteHost,
        item: Uuid,
        account: Option<&str>,
    ) -> Result<Vec<Episode>, ApiError> {
        let page = self.show_of(host, item, account)?;
        let items = page["items"].as_array().into_iter().flatten();
        let episode =
            |item: &Value| Some((item["id"].as_str()?.to_owned(), item["season"].as_u64()));
        Ok(items.filter_map(episode).collect())
    }

    /// Each row is a folder of its own, so a slow one holds up no other.
    fn home(&self) -> Value {
        let row = |role: &str, title: &str| {
            json!({"id":format!("jellyfin.{role}"),"type":"folder","source":"jellyfin",
                "role":role,"title":title})
        };
        let rows = vec![
            row("continue", "Continue watching"),
            row("next", "Next episode"),
            row("recent", "Recently added"),
            row("suggested", "Suggested"),
        ];
        self.page("Home", "list", rows, None)
    }

    /// The main film library keeps one id whatever the server calls it. Others
    /// stand beside it, never mixed into it. A library that is neither for films
    /// nor for shows is a folder with its own name.
    fn top(&self, libraries: &RemoteLibraries, youtube: bool) -> Value {
        let films = &libraries.films;
        let folder = |id: &str, source: &str, role: &str, title: &str| json!({"id":id,"type":"folder","source":source,"role":role,"title":title});
        let mut items = vec![folder(
            "jellyfin.continue",
            "jellyfin",
            "continue",
            "Continue watching",
        )];
        let main = films
            .first()
            .filter(|_| films.len() > 1)
            .and_then(|main| main["title"].as_str())
            .unwrap_or("Movies");
        items.push(folder("jellyfin.movies", "jellyfin", "movies", main));
        items.extend(films.iter().skip(1).filter_map(|film| {
            let library = Uuid::try_parse(film["id"].as_str()?).ok()?;
            Some(folder(
                &movies_id(library),
                "jellyfin",
                "movies",
                film["title"].as_str()?,
            ))
        }));
        items.push(folder("jellyfin.shows", "jellyfin", "shows", "TV shows"));
        items.extend(libraries.others.iter().filter_map(|library| {
            let root = Uuid::try_parse(library["id"].as_str()?).ok()?;
            let title = library["title"].as_str()?;
            Some(folder(&folder_id(root, root), "jellyfin", "library", title))
        }));
        if youtube {
            items.push(folder(
                "youtube.subscriptions",
                "youtube",
                "subscriptions",
                "Subscriptions",
            ));
        }
        self.page("OK Player", "list", items, None)
    }

    pub(super) fn search(
        &self,
        host: &dyn RemoteHost,
        source: &str,
        query: &str,
        cursor: Option<&str>,
    ) -> Result<Value, ApiError> {
        let query = query.trim();
        if query.is_empty() || query.chars().count() > MAX_QUERY {
            return Err(ApiError::bad_request());
        }
        match source {
            "jellyfin" => {
                let (shows, films) = in_turn(TURN, || {
                    // The client is free between the two questions and after them. When something
                    // was hidden or refused meanwhile, both answers may still name it.
                    for _ in 0..2 {
                        let shows =
                            self.jellyfin(host, |client| client.remote_search_shows(query))?;
                        let films = self.films(host, query)?;
                        if shows.may_be_shown() {
                            return Ok((shows, films));
                        }
                    }
                    Err(unavailable("The libraries have changed. Search again."))
                })?;
                let mut missing = shows.missing;
                let films = films.unwrap_or_else(|why| {
                    missing = Some(why);
                    Vec::new()
                });
                // A show comes before its own episodes, and says what it is.
                let mut items: Vec<_> = shows
                    .found
                    .iter()
                    .filter_map(|(root, show)| {
                        let id = Uuid::try_parse(show["id"].as_str()?).ok()?;
                        let mut item = folder(show, *root, id);
                        item["subtitle"] = "TV show".into();
                        Some(item)
                    })
                    .collect();
                items.extend(films.iter().filter_map(|row| video(row, true)));
                // Nothing was found, but not everything was searched.
                if let Some(why) = missing.filter(|_| items.is_empty()) {
                    return Err(unavailable(why));
                }
                Ok(self.page(query, "list", items, None))
            }
            "youtube" if host.features().youtube => {
                // Never with the account: a signed search can end up in its history.
                let page = self
                    .youtube
                    .search_youtube(BrowseIdentity::SignedOut, query, cursor)
                    .map_err(youtube_error)?;
                Ok(self.youtube_page(query, page))
            }
            "youtube" => Err(unavailable("This player does not play YouTube.")),
            _ => Err(ApiError::bad_request()),
        }
    }

    /// A picture of a library item. Other pictures are public links.
    pub(super) fn artwork(&self, host: &dyn RemoteHost, item: Uuid) -> Result<Vec<u8>, ApiError> {
        self.picture(host, item, false)
    }

    pub(super) fn picture(
        &self,
        host: &dyn RemoteHost,
        item: Uuid,
        wide: bool,
    ) -> Result<Vec<u8>, ApiError> {
        let plan = self.jellyfin(host, |client| client.plan_picture(item, wide))?;
        let data = in_turn(TURN, || plan.fetch()).map_err(|reason| match reason {
            RemoteFailure::Unavailable(message) => unavailable(message),
            _ => no_picture(),
        })?;
        self.jellyfin(host, |client| client.finish_picture(item, &plan, data))
            .map_err(|error| match error.status {
                404 => no_picture(),
                _ => error,
            })
    }

    /// Turn an id the phone sent back into something the shell can open.
    pub(super) fn choose(&self, host: &dyn RemoteHost, id: &str) -> Result<Chosen, ApiError> {
        if let Some(item) = id
            .strip_prefix("jellyfin.video.")
            .and_then(|item| Uuid::try_parse(item).ok())
        {
            let row = self.jellyfin(host, |client| client.remote_adopt(item))?;
            // The client looks rows up by the server's own spelling of the id.
            let item = row["id"].as_str().ok_or_else(stale)?.to_owned();
            return Ok(Chosen {
                title: row["title"].as_str().unwrap_or_default().to_owned(),
                media: PlayMedia::Jellyfin {
                    item,
                    position: row["position"].as_f64().unwrap_or(0.0),
                    edition: row["positionEdition"].as_str().map(str::to_owned),
                },
            });
        }
        if let Some(video) = id
            .strip_prefix("youtube.video.")
            .filter(|video| host.features().youtube && is_video_id(video))
        {
            let video = FeedVideo {
                video_id: video.to_owned(),
                ..FeedVideo::default()
            };
            return Ok(Chosen {
                title: self
                    .known(id)
                    .map_or_else(|| "YouTube video".to_owned(), |known| known.title),
                media: PlayMedia::Youtube {
                    url: video.watch_url(),
                },
            });
        }
        Err(stale())
    }

    pub(super) fn known(&self, id: &str) -> Option<Known> {
        self.known_items().items.get(id).cloned()
    }

    fn known_items(&self) -> MutexGuard<'_, KnownItems> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn remember(&self, item: &Value) {
        let (Some(id), Some(title)) = (item["id"].as_str(), item["title"].as_str()) else {
            return;
        };
        let text = |key: &str| item[key].as_str().map(str::to_owned);
        let known = Known {
            title: title.to_owned(),
            subtitle: text("subtitle"),
            artwork: text("artwork"),
        };
        let mut store = self.known_items();
        if store.items.insert(id.to_owned(), known).is_none() {
            store.order.push_back(id.to_owned());
            if store.order.len() > MAX_KNOWN
                && let Some(oldest) = store.order.pop_front()
            {
                store.items.remove(&oldest);
            }
        }
    }

    /// The films of a search, or why they are missing. After a turn that is over nobody waits for the
    /// client again.
    pub(super) fn films(
        &self,
        host: &dyn RemoteHost,
        query: &str,
    ) -> Result<Result<Vec<Value>, &'static str>, ApiError> {
        if turn_is_over() {
            return Ok(Err(RemoteFailure::away()));
        }
        self.jellyfin(host, |client| match client.remote_search(query) {
            Err(RemoteFailure::Refused(why) | RemoteFailure::Unavailable(why)) => Ok(Err(why)),
            answer => answer.map(|page| Ok(page.rows)),
        })
    }

    /// Whether a request has its turn. Its time runs by then.
    #[cfg(test)]
    pub(super) fn is_in_turn(&self) -> bool {
        self.turn.try_lock().is_err()
    }

    pub(super) fn jellyfin<T>(
        &self,
        host: &dyn RemoteHost,
        work: impl FnOnce(&mut Jellyfin) -> Result<T, RemoteFailure>,
    ) -> Result<T, ApiError> {
        let client = host.jellyfin().ok_or_else(signed_out)?;
        // The phone waits for the others too.
        let result = in_turn(TURN, || {
            let turn = self.turn.lock().unwrap_or_else(PoisonError::into_inner);
            let result = match client.lock() {
                Ok(mut client) => {
                    // Under the same lock as the work. The account can change until then.
                    let account = client.account().map(|account| account.id);
                    if !host.may_see(account.as_deref()) {
                        return Err(super::users::busy());
                    }
                    client.lists_own_places(host.is_this_device());
                    work(&mut client)
                }
                Err(_) => return Err(unavailable("Jellyfin is unavailable.")),
            };
            // The lock is not fair. Give a waiting window the time to take it.
            std::thread::sleep(Duration::from_millis(1));
            drop(turn);
            Ok(result)
        })?;
        result.map_err(|failure| match failure {
            RemoteFailure::SignedOut => signed_out(),
            RemoteFailure::Unknown => stale(),
            RemoteFailure::Refused(message) | RemoteFailure::Unavailable(message) => {
                unavailable(message)
            }
        })
    }

    fn page(&self, title: &str, layout: &str, items: Vec<Value>, next: Option<String>) -> Value {
        for item in &items {
            self.remember(item);
        }
        json!({"title":title,"layout":layout,"next":next,"items":items})
    }

    fn videos(&self, title: &str, layout: &str, page: RemotePage) -> Value {
        let items = page
            .rows
            .iter()
            .filter_map(|row| video(row, true))
            .collect();
        self.page(title, layout, items, page.next.map(|next| next.to_string()))
    }

    fn shows(&self, host: &dyn RemoteHost, cursor: Option<&str>) -> Result<Value, ApiError> {
        let roots = self.jellyfin(host, |client| client.remote_roots("tvshows"))?;
        let ids: Vec<_> = roots
            .iter()
            .filter_map(|root| Uuid::try_parse(root["id"].as_str()?).ok())
            .collect();
        // A single library needs no page of its own.
        if let [root] = ids[..] {
            return self.folder(host, "TV shows", root, root, cursor);
        }
        let items = roots
            .iter()
            .zip(ids)
            .map(|(entry, root)| folder(entry, root, root))
            .collect();
        Ok(self.page("TV shows", "list", items, None))
    }

    fn folder(
        &self,
        host: &dyn RemoteHost,
        title: &str,
        root: Uuid,
        parent: Uuid,
        cursor: Option<&str>,
    ) -> Result<Value, ApiError> {
        let offset = offset(cursor)?;
        // Photos count towards a page and are not offered. A phone takes a page without any item for
        // the end of the list, so the next one is read for it.
        let mut missing_count = 0usize;
        let mut missing_text: Option<String> = None;
        let page = in_turn(TURN, || {
            let mut page =
                self.jellyfin(host, |client| client.remote_children(root, parent, offset))?;
            missing_count += page.missing_count;
            if page.missing.is_some() {
                missing_text = page.missing.clone();
            }
            for _ in 0..MAX_PAGES_WITHOUT_ITEMS {
                let Some(next) = page.next else { break };
                if turn_is_over() || page.rows.iter().any(is_offered) {
                    break;
                }
                page = self.jellyfin(host, |client| client.remote_children(root, parent, next))?;
                missing_count += page.missing_count;
                if page.missing.is_some() {
                    missing_text = page.missing.clone();
                }
            }
            Ok::<_, ApiError>(page)
        })?;
        let mut episodes = false;
        let items = page
            .rows
            .iter()
            .filter(|entry| is_offered(entry))
            .filter_map(|entry| {
                if entry["folder"] == true {
                    let child = Uuid::try_parse(entry["id"].as_str()?).ok()?;
                    return Some(folder(entry, root, child));
                }
                episodes |= entry["video"]["kind"] == "Episode";
                video(&entry["video"], false)
            })
            .collect();
        let layout = if episodes { "videos" } else { "posters" };
        let mut answer = self.page(title, layout, items, page.next.map(|next| next.to_string()));
        if missing_count > 0 {
            answer["missing"] = collections_missing(missing_count).into();
        } else if let Some(why) = missing_text {
            answer["missing"] = why.into();
        }
        Ok(answer)
    }

    fn subscriptions(
        &self,
        host: &dyn RemoteHost,
        cursor: Option<&str>,
    ) -> Result<Value, ApiError> {
        let supplied = match host.youtube_account() {
            YoutubeAccount::Cookies(cookies) => cookies,
            none => {
                *self.youtube_session() = YoutubeSession::default();
                let private = matches!(none, YoutubeAccount::Private);
                return Err(youtube_error(if private {
                    BrowseError::PrivateSession
                } else {
                    BrowseError::SignInRequired
                }));
            }
        };
        let (mut live, mut channel) = {
            let mut session = self.youtube_session();
            if session.supplied != supplied {
                if !same_sign_in(&session.supplied, &supplied) {
                    session.channel = None;
                }
                session.live.clone_from(&supplied);
                session.supplied.clone_from(&supplied);
                session.offered.clear();
            }
            if cursor.is_some_and(|cursor| !session.offered.iter().any(|page| page == cursor)) {
                return Err(stale());
            }
            (session.live.clone(), session.channel.clone())
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let rotated = Arc::new(Mutex::new(Vec::new()));
        let client = self.youtube.clone().collecting_rotated(rotated.clone());
        let rotated =
            || std::mem::take(&mut *rotated.lock().unwrap_or_else(PoisonError::into_inner));
        // They count at once, whatever becomes of the list.
        let renew = |renewed: &[WebCookie]| {
            let mut session = self.youtube_session();
            if session.supplied == supplied {
                crate::youtube_signing::apply_cookie_updates(&mut session.live, renewed, now);
            }
        };
        // A list begun without the channel goes on without it.
        if channel.is_none() && cursor.is_none() {
            let found = client.fetch_active_channel(BrowseIdentity::Account(&live));
            let renewed = rotated();
            renew(&renewed);
            crate::youtube_signing::apply_cookie_updates(&mut live, &renewed, now);
            let mut session = self.youtube_session();
            if same_sign_in(&session.supplied, &supplied) {
                if session.channel.is_none()
                    && let Ok(found) = found
                {
                    session.channel = Some(found);
                    session.offered.clear();
                }
                channel.clone_from(&session.channel);
            }
        }
        // The session may have become private while YouTube was asked.
        same_account(host, &supplied)?;
        let page = client
            .with_channel(channel.as_ref())
            .fetch_subscriptions(BrowseIdentity::Account(&live), cursor);
        renew(&rotated());
        let page = page.map_err(youtube_error)?;
        // Nor is a list shown that belongs to somebody else by now.
        same_account(host, &supplied)?;
        let mut session = self.youtube_session();
        if same_sign_in(&session.supplied, &supplied) && session.channel != channel {
            return Err(stale());
        }
        if session.supplied == supplied
            && let Some(next) = &page.continuation
            && !session.offered.contains(next)
        {
            session.offered.push_back(next.clone());
            if session.offered.len() > MAX_CURSORS {
                session.offered.pop_front();
            }
        }
        drop(session);
        let title = if channel.is_some() {
            "Subscriptions"
        } else {
            "Subscriptions of your personal channel"
        };
        Ok(self.youtube_page(title, page))
    }

    fn youtube_session(&self) -> MutexGuard<'_, YoutubeSession> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn youtube_page(&self, title: &str, page: BrowsePage) -> Value {
        let items = page
            .videos
            .iter()
            // A premiere that has not started has nothing to play.
            .filter(|video| !video.is_upcoming_premiere && is_video_id(&video.video_id))
            .map(youtube_video)
            .collect();
        self.page(title, "videos", items, page.continuation)
    }
}

/// Refuses when the session is private or the sign-in is another one now.
fn same_account(host: &dyn RemoteHost, supplied: &[WebCookie]) -> Result<(), ApiError> {
    match host.youtube_account() {
        YoutubeAccount::Private => Err(youtube_error(BrowseError::PrivateSession)),
        YoutubeAccount::SignedOut => Err(youtube_error(BrowseError::SignInRequired)),
        YoutubeAccount::Cookies(now) if same_sign_in(&now, supplied) => Ok(()),
        YoutubeAccount::Cookies(_) => Err(stale()),
    }
}

fn offset(cursor: Option<&str>) -> Result<u32, ApiError> {
    cursor.map_or(Ok(0), |cursor| {
        cursor.parse().map_err(|_| ApiError::bad_request())
    })
}

pub(super) fn library_artwork(item: Uuid) -> String {
    format!("/v1/artwork?id=jellyfin.{}", item.simple())
}

/// What a phone gets of a folder: videos, and folders that can hold some. Jellyfin calls a directory
/// with a photo in it a photo album, also when videos lie beside it. Music has its own rules in the
/// player and is not offered.
fn is_offered(entry: &Value) -> bool {
    if entry["folder"] == true {
        return matches!(
            entry["kind"].as_str(),
            Some("Series" | "Season" | "Folder" | "BoxSet" | "PhotoAlbum")
        );
    }
    entry["video"].is_object()
}

fn folder(entry: &Value, root: Uuid, id: Uuid) -> Value {
    let mut item = Map::new();
    item.insert("id".into(), folder_id(root, id).into());
    item.insert("type".into(), "folder".into());
    item.insert("source".into(), "jellyfin".into());
    item.insert("title".into(), entry["title"].clone());
    if entry["artwork"] == true {
        item.insert("artwork".into(), library_artwork(id).into());
    }
    Value::Object(item)
}

/// A library row the way the contract shows it. `name_series` is for lists
/// that mix shows. Inside a season the heading already says it.
fn video(row: &Value, name_series: bool) -> Option<Value> {
    let id = Uuid::try_parse(row["id"].as_str()?).ok()?;
    let mut item = Map::new();
    item.insert("id".into(), jellyfin_video_id(id).into());
    item.insert("type".into(), "video".into());
    item.insert("source".into(), "jellyfin".into());
    // A list can mix them, and the phone has a tab for each.
    match row["kind"].as_str() {
        Some("Episode") => item.insert("role".into(), "episode".into()),
        Some("Movie") => item.insert("role".into(), "movie".into()),
        _ => None,
    };
    item.insert("title".into(), row["title"].as_str()?.into());
    let subtitle = if row["kind"] == "Episode" {
        let number = match (row["season"].as_u64(), row["episode"].as_u64()) {
            (Some(season), Some(episode)) => Some(format!("S{season} E{episode}")),
            (None, Some(episode)) => Some(format!("Episode {episode}")),
            _ => None,
        };
        let series = row["series"]
            .as_str()
            .filter(|_| name_series)
            .map(str::to_owned);
        let parts: Vec<_> = series.into_iter().chain(number).collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    } else {
        row["year"].as_u64().map(|year| year.to_string())
    };
    if let Some(subtitle) = subtitle {
        item.insert("subtitle".into(), subtitle.into());
    }
    let positive = |key: &str| {
        row[key]
            .as_f64()
            .filter(|value| value.is_finite() && *value > 0.0)
    };
    if let Some(duration) = positive("duration") {
        item.insert("duration".into(), duration.into());
    }
    if let Some(progress) = positive("progress") {
        item.insert("progress".into(), progress.min(1.0).into());
    }
    if let Some(text) = row["overview"].as_str().map(str::trim)
        && !text.is_empty()
    {
        let mut overview: String = text.chars().take(MAX_OVERVIEW).collect();
        if overview.len() < text.len() {
            overview.push('…');
        }
        item.insert("overview".into(), overview.into());
    }
    if row["artwork"] == true && row["posterHidden"] != true {
        item.insert("artwork".into(), library_artwork(id).into());
    }
    Some(Value::Object(item))
}

/// A title among covers. An episode's own picture is a still that does not name its show.
fn cover(row: &Value) -> Option<Value> {
    let mut item = video(row, true)?;
    if let Some(show) = row["seriesPoster"]["id"].as_str()
        && let Ok(show) = Uuid::try_parse(show)
    {
        item["artwork"] = library_artwork(show).into();
    }
    Some(item)
}

pub(super) fn youtube_video(video: &FeedVideo) -> Value {
    let mut item = Map::new();
    item.insert("id".into(), youtube_video_id(&video.video_id).into());
    item.insert("type".into(), "video".into());
    item.insert("source".into(), "youtube".into());
    item.insert("title".into(), video.title.clone().into());
    let when = if video.is_live {
        Some("Live")
    } else {
        video.published_text.as_deref()
    };
    let parts: Vec<_> = video
        .channel_name
        .as_deref()
        .into_iter()
        .chain(when)
        .collect();
    if !parts.is_empty() {
        item.insert("subtitle".into(), parts.join(" · ").into());
    }
    if let Some(duration) = video.duration_seconds.filter(|seconds| *seconds > 0) {
        item.insert("duration".into(), f64::from(duration).into());
    }
    if let Some(percent) = video.yt_watched_percent.filter(|percent| *percent > 0) {
        item.insert(
            "progress".into(),
            (f64::from(percent.min(100)) / 100.0).into(),
        );
    }
    if let Some(picture) = video
        .thumbnail_url
        .as_deref()
        .filter(|url| url.starts_with("https://"))
    {
        item.insert("artwork".into(), picture.into());
    }
    Value::Object(item)
}

fn unavailable(message: &str) -> ApiError {
    ApiError::new(503, "unavailable", message)
}

fn signed_out() -> ApiError {
    unavailable("Sign in to Jellyfin on the player.")
}

fn stale() -> ApiError {
    ApiError::new(404, "not_found", "This list is out of date. Open it again.")
}

pub(super) fn no_picture() -> ApiError {
    ApiError::new(404, "not_found", "There is no picture.")
}

pub(super) fn youtube_error(error: BrowseError) -> ApiError {
    match error {
        BrowseError::PrivateSession => {
            unavailable("Subscriptions are off during a Private Session on the player.")
        }
        BrowseError::SignInRequired => {
            unavailable("Sign in to YouTube on the player to see subscriptions.")
        }
        BrowseError::SessionExpired { .. } => {
            unavailable("The YouTube sign-in on the player has expired. Sign in there again.")
        }
        BrowseError::InvalidRequest(_) => ApiError::bad_request(),
        other => unavailable(other.user_message()),
    }
}
