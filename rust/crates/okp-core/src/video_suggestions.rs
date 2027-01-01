//! Videos that a service of the viewer's own suggests.
//!
//! Anybody can write such a service: it is JSON over HTTP, version 1. `POST /recommend` answers with
//! video ids and a short reason for each, `POST /feedback` takes what the viewer thinks of one. The
//! player knows an address and a key, and nothing of where the suggestions come from.
//!
//! Without a service, and with one that is away, slow or talks nonsense, there are no suggestions and
//! nothing else is different: every failure here is an absence, not a message.
//!
//! What goes to the service: how many suggestions are wanted, which of its own suggestions have been
//! watched to the end, and the votes. Nothing else of what was watched. The caller keeps a private
//! session away from here.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use ureq::http::Uri;

use crate::youtube_browse::is_video_id;

/// The address and the key, in the directory of the settings.
pub const SERVICE_FILE: &str = "video-suggestions.json";
/// The votes, in the directory of the state.
pub const VOTES_FILE: &str = "video-suggestion-votes.json";
/// The videos that the service keeps away from every list, in the directory of the state.
pub const UNWANTED_FILE: &str = "video-suggestion-unwanted.json";

const VERSION: u64 = 1;
/// For everything together, from the name of the server to the last byte.
const DEADLINE: Duration = Duration::from_millis(800);
const MAX_REPLY: u64 = 32 * 1024;
const MAX_FILE: u64 = 1024 * 1024;
const MAX_ITEMS: usize = 20;
const MAX_WATCHED: usize = 100;
const MAX_TEXT: usize = 160;
const MAX_TITLE: usize = 300;
const MAX_VOTES: usize = 5_000;
const MAX_UNWANTED: usize = 1_000;
/// A week.
const MAX_SECONDS: u64 = 604_800;
const MAX_ADDRESS: usize = 512;

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct Service {
    pub address: String,
    #[serde(default)]
    pub key: String,
    /// Switched off, it is remembered but not asked.
    #[serde(default)]
    pub on: bool,
}

impl Service {
    #[must_use]
    pub fn load(directory: &Path) -> Option<Self> {
        let service: Self = read(&directory.join(SERVICE_FILE))?;
        (checked_address(&service.address).as_ref() == Ok(&service.address)).then_some(service)
    }

    /// Only the viewer can read the file: the key is in it.
    pub fn save(&self, directory: &Path) -> io::Result<()> {
        write(directory, SERVICE_FILE, self)
    }

    /// Forget the address and the key.
    pub fn remove(directory: &Path) -> io::Result<()> {
        match std::fs::remove_file(directory.join(SERVICE_FILE)) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// The address as it is kept, or what is wrong with it. The key goes there, so it is encrypted on the
/// way unless the service is on this computer.
pub fn checked_address(text: &str) -> Result<String, &'static str> {
    const WRONG: &str = "Enter the address of the service, like https://suggestions.example.com";
    let text = text.trim().trim_end_matches('/');
    if text.len() > MAX_ADDRESS {
        return Err(WRONG);
    }
    let uri: Uri = text.parse().map_err(|_| WRONG)?;
    let host = uri.host().filter(|host| !host.is_empty()).ok_or(WRONG)?;
    if uri.query().is_some() || uri.authority().is_none_or(|it| it.as_str().contains('@')) {
        return Err(WRONG);
    }
    let here = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
    match uri.scheme_str() {
        Some("https") => Ok(text.to_owned()),
        Some("http") if here => Ok(text.to_owned()),
        Some("http") => Err("Use https:// for a service on another computer"),
        _ => Err(WRONG),
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Vote {
    Yes,
    No,
    Known,
    /// The viewer took the vote back.
    Clear,
}

impl Vote {
    /// The viewer does not want to see it again.
    #[must_use]
    pub fn hides(self) -> bool {
        matches!(self, Self::No | Self::Known)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Suggestion {
    pub id: String,
    /// Not every service has it. The player shows no video without one.
    pub title: Option<String>,
    pub author: Option<String>,
    pub reason: String,
    /// What a row of videos leads to, and the place of this one in it.
    pub goal: Option<String>,
    pub step: Option<u8>,
    pub learn: Option<String>,
    /// How long the video is.
    pub seconds: Option<u32>,
    /// What the service remembers of an earlier vote.
    pub vote: Option<Vote>,
}

/// What a service answers.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Reply {
    pub suggestions: Vec<Suggestion>,
    /// Videos that the viewer wants to see in no list of the page. `None`: the service says nothing of
    /// them, and what it said before stays.
    pub unwanted: Option<BTreeSet<String>>,
}

/// A reply, with its suggestions in their order. `None`: this is no reply of version 1. A suggestion or
/// an id that is broken is left out, and the others stay.
#[must_use]
pub fn parse(reply: &[u8]) -> Option<Reply> {
    let reply: Value = serde_json::from_slice(reply).ok()?;
    if reply["v"].as_u64() != Some(VERSION) {
        return None;
    }
    let items = reply["items"].as_array()?;
    let mut seen = HashSet::new();
    let suggestions = items.iter().filter_map(suggestion);
    Some(Reply {
        suggestions: suggestions
            .filter(|it| seen.insert(it.id.clone()))
            .take(MAX_ITEMS)
            .collect(),
        unwanted: reply["hidden"].as_array().map(|ids| {
            let ids = ids.iter().filter_map(Value::as_str);
            ids.filter(|id| is_video_id(id))
                .take(MAX_UNWANTED)
                .map(str::to_owned)
                .collect()
        }),
    })
}

/// What the service kept away when it answered last.
#[must_use]
pub fn load_unwanted(directory: &Path) -> BTreeSet<String> {
    let mut ids: BTreeSet<String> = read(&directory.join(UNWANTED_FILE)).unwrap_or_default();
    ids.retain(|id| is_video_id(id));
    ids
}

pub fn save_unwanted(directory: &Path, ids: &BTreeSet<String>) -> io::Result<()> {
    write(directory, UNWANTED_FILE, ids)
}

/// `new` after an answer of the viewer: what was there before stays in the order it had, and only what
/// was not there comes in where the service put it. Nobody's card moves to another place by itself.
#[must_use]
pub fn in_place(old: &[Suggestion], mut new: Vec<Suggestion>) -> Vec<Suggestion> {
    let stays = |it: &Suggestion| old.iter().any(|before| before.id == it.id);
    let places: Vec<usize> = (0..new.len()).filter(|i| stays(&new[*i])).collect();
    let in_order = old
        .iter()
        .filter_map(|it| new.iter().find(|next| next.id == it.id));
    let in_order: Vec<Suggestion> = in_order.cloned().collect();
    for (place, it) in places.into_iter().zip(in_order) {
        new[place] = it;
    }
    new
}

fn suggestion(item: &Value) -> Option<Suggestion> {
    let id = item["id"].as_str().filter(|id| is_video_id(id))?;
    item["score"].as_u64().filter(|score| *score <= 100)?;
    Some(Suggestion {
        id: id.to_owned(),
        title: text(&item["title"], MAX_TITLE),
        author: text(&item["author"], MAX_TEXT),
        reason: text(&item["reason"], MAX_TEXT)?,
        goal: text(&item["goal"], MAX_TEXT),
        step: item["step"]
            .as_u64()
            .and_then(|step| u8::try_from(step).ok())
            .filter(|step| (1..=20).contains(step)),
        learn: text(&item["learn"], MAX_TEXT),
        seconds: item["seconds"]
            .as_u64()
            .filter(|seconds| (1..=MAX_SECONDS).contains(seconds))
            .and_then(|seconds| u32::try_from(seconds).ok()),
        vote: serde_json::from_value(item["vote"].clone())
            .ok()
            .filter(|vote| *vote != Vote::Clear),
    })
}

/// Text to be read: nothing that turns the line around, breaks it or cannot be seen.
fn text(value: &Value, most: usize) -> Option<String> {
    let text = value.as_str()?.trim();
    let unseen = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    (!text.is_empty() && text.chars().count() <= most && !text.chars().any(unseen))
        .then(|| text.to_owned())
}

/// What the service suggests now. Blocking, for 0.8 seconds at most. `watched`: suggestions of its own
/// that the viewer has seen to the end.
#[must_use]
pub fn ask(service: &Service, watched: &[String]) -> Option<Reply> {
    let watched = &watched[watched.len().saturating_sub(MAX_WATCHED)..];
    let mut body = json!({"v": VERSION, "limit": MAX_ITEMS});
    if !watched.is_empty() {
        body["watched"] = json!(watched);
    }
    let (status, reply) = post(service, "/recommend", &body)?;
    (status == 200).then(|| parse(&reply)).flatten()
}

/// Tell the votes, and return those that need not be told again. Blocking: each has its 0.8 seconds,
/// and the first that does not arrive ends it.
#[must_use]
pub fn tell(service: &Service, votes: Vec<(String, Vote)>) -> Vec<(String, Vote)> {
    let arrives = |(id, vote): &(String, Vote)| {
        let body = json!({"v": VERSION, "id": id, "vote": vote});
        match post(service, "/feedback", &body) {
            Some((200, reply)) => serde_json::from_slice::<Value>(&reply)
                .is_ok_and(|reply| reply["saved"].as_bool() == Some(true)),
            // A service need not take votes, and one that refuses this vote will refuse it again.
            Some((status, _)) => matches!(status, 400 | 404 | 405 | 501),
            None => false,
        }
    };
    votes.into_iter().take_while(arrives).collect()
}

fn post(service: &Service, path: &str, body: &Value) -> Option<(u16, Vec<u8>)> {
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(DEADLINE))
            .max_redirects(0)
            .max_redirects_will_error(false)
            .http_status_as_error(false)
            .build(),
    );
    let mut request = agent
        .post(format!("{}{path}", service.address))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json");
    if !service.key.is_empty() {
        request = request.header("Authorization", format!("Bearer {}", service.key));
    }
    let mut reply = request.send(body.to_string().as_bytes()).ok()?;
    let status = reply.status().as_u16();
    if status != 200 {
        return Some((status, Vec::new()));
    }
    let json = reply
        .headers()
        .get("Content-Type")
        .and_then(|it| it.to_str().ok())
        .is_some_and(|it| it.split(';').next().unwrap_or("").trim() == "application/json");
    if !json {
        return None;
    }
    let body = reply.body_mut().with_config().limit(MAX_REPLY);
    Some((status, body.read_to_vec().ok()?))
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Cast {
    vote: Vote,
    /// The service has it.
    #[serde(default)]
    told: bool,
}

/// The votes of the viewer. Each is on the disk before anything is sent, and stays to be sent until the
/// service has it.
#[derive(Debug, Default)]
pub struct Votes {
    file: PathBuf,
    cast: BTreeMap<String, Cast>,
}

impl Votes {
    #[must_use]
    pub fn load(directory: &Path) -> Self {
        let file = directory.join(VOTES_FILE);
        let mut cast: BTreeMap<String, Cast> = read(&file).unwrap_or_default();
        cast.retain(|id, _| is_video_id(id));
        Self { file, cast }
    }

    #[must_use]
    pub fn of(&self, id: &str) -> Option<Vote> {
        let vote = self.cast.get(id)?.vote;
        (vote != Vote::Clear).then_some(vote)
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.cast.is_empty()
    }

    /// The viewer's own word about it, also when that was to take the vote back.
    #[must_use]
    pub fn knows(&self, id: &str) -> bool {
        self.cast.contains_key(id)
    }

    pub fn cast(&mut self, id: &str, vote: Vote) -> io::Result<()> {
        if !is_video_id(id) || (self.cast.len() >= MAX_VOTES && !self.knows(id)) {
            return Err(io::Error::from(io::ErrorKind::InvalidInput));
        }
        let before = self.cast.insert(id.to_owned(), Cast { vote, told: false });
        let saved = self.save();
        if saved.is_err() {
            match before {
                Some(before) => self.cast.insert(id.to_owned(), before),
                None => self.cast.remove(id),
            };
        }
        saved
    }

    /// What the service does not have yet.
    #[must_use]
    pub fn untold(&self) -> Vec<(String, Vote)> {
        let untold = self.cast.iter().filter(|(_, cast)| !cast.told);
        untold.map(|(id, cast)| (id.clone(), cast.vote)).collect()
    }

    /// A vote that changed while it was on its way is still to be told.
    pub fn told(&mut self, votes: &[(String, Vote)]) -> io::Result<()> {
        for (id, vote) in votes {
            if let Some(cast) = self.cast.get_mut(id).filter(|cast| cast.vote == *vote) {
                cast.told = true;
            }
        }
        self.save()
    }

    /// Another service, or none: nothing that waits is for it.
    pub fn forget_untold(&mut self) -> io::Result<()> {
        for cast in self.cast.values_mut() {
            cast.told = true;
        }
        self.save()
    }

    fn save(&self) -> io::Result<()> {
        let directory = self.file.parent().ok_or(io::ErrorKind::NotFound)?;
        write(directory, VOTES_FILE, &self.cast)
    }
}

fn read<T: for<'a> Deserialize<'a>>(path: &Path) -> Option<T> {
    let about = std::fs::symlink_metadata(path).ok()?;
    if !about.is_file() || about.len() > MAX_FILE {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

fn write(directory: &Path, name: &str, value: &impl Serialize) -> io::Result<()> {
    std::fs::create_dir_all(directory)?;
    // Made for the viewer alone, and it stays so.
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(&serde_json::to_vec_pretty(value)?)?;
    file.as_file().sync_all()?;
    file.persist(directory.join(name))?;
    Ok(())
}

#[cfg(test)]
#[path = "video_suggestions_tests.rs"]
mod tests;
