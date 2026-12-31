//! Fetch a listed picture without holding a playback or browsing turn across the network.
use super::{
    ARTWORK_BATCH, Action, Catalogue, Failure, Jellyfin, Scope, Server, Session, Visibility,
    download_artwork, posters, refusal,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::sync::{Arc, Condvar, Mutex};
use uuid::Uuid;

static ACTIVE: Mutex<usize> = Mutex::new(0);
static FREE: Condvar = Condvar::new();

struct Permit;

impl Permit {
    fn take() -> Self {
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = FREE
            .wait_while(active, |n| *n >= 4)
            .unwrap_or_else(|e| e.into_inner());
        *count += 1;
        Self
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) -= 1;
        FREE.notify_one();
    }
}

#[derive(PartialEq)]
struct Version {
    kind: &'static str,
    tag: Option<String>,
    photo: bool,
}

impl Version {
    fn of(catalogue: &Catalogue, id: &str, wide: bool) -> Self {
        let row = catalogue
            .artwork_row(id)
            .or_else(|| catalogue.series_poster(id));
        let kind = if wide {
            "Backdrop/0"
        } else {
            match row.and_then(|r| r["artworkKind"].as_str()) {
                Some("Thumb") => "Thumb",
                Some("Backdrop/0") => "Backdrop/0",
                _ => "Primary",
            }
        };
        let field = if wide { "backdropTag" } else { "artworkTag" };
        Self {
            kind,
            tag: row.and_then(|r| r[field].as_str()).map(str::to_owned),
            photo: row.is_some_and(|r| r["kind"] == "Photo"),
        }
    }
}

pub(crate) struct Picture {
    server: Arc<Server>,
    policy: Arc<Visibility>,
    id: String,
    version: Version,
    wide: bool,
    cache: Option<posters::Cache>,
}

pub(crate) struct Download {
    bytes: Vec<u8>,
    write: Option<std::path::PathBuf>,
}

impl Picture {
    pub(super) fn new(
        client: &Jellyfin,
        server: &Arc<Server>,
        catalogue: &Catalogue,
        id: String,
        wide: bool,
    ) -> Result<Self, Failure> {
        let version = Version::of(catalogue, &id, wide);
        let cache = if wide || version.photo {
            None
        } else {
            client.viewing.posters.clone()
        };
        Ok(Self {
            server: server.clone(),
            policy: server.visibility()?,
            id,
            version,
            wide,
            cache,
        })
    }

    pub(super) fn matches(&self, server: &Arc<Server>, catalogue: &Catalogue) -> bool {
        !server.stopped()
            && Arc::ptr_eq(server, &self.server)
            && server
                .visibility()
                .is_ok_and(|p| Arc::ptr_eq(&p, &self.policy))
            && catalogue.allows_artwork(&self.id)
            && (!self.wide || catalogue.title(&self.id).is_ok())
            && self.version == Version::of(catalogue, &self.id, self.wide)
    }

    pub(crate) fn fetch(&self) -> Option<Download> {
        let _permit = Permit::take();
        if self.server.stopped() || !Arc::ptr_eq(&self.server.visibility().ok()?, &self.policy) {
            return None;
        }
        let path = self
            .cache
            .as_ref()
            .and_then(|cache| cache.path(&self.id, self.version.tag.as_deref()?).ok());
        if let Some(bytes) = path.as_deref().and_then(posters::read) {
            return Some(Download { bytes, write: None });
        }
        let bytes = download_artwork(&self.server, &self.id, self.version.kind, self.wide).ok()?;
        Some(Download { bytes, write: path })
    }
}

impl Download {
    /// Only after the current client has checked the grant again.
    pub(super) fn finish(self) -> Vec<u8> {
        if let Some(path) = self.write {
            let _ = posters::save(&path, &self.bytes);
        }
        self.bytes
    }
}

impl Jellyfin {
    /// Like request, but an image read yields the client to navigation, sign-out and playback.
    #[must_use]
    pub fn shared_request(client: &Mutex<Self>, request: &[u8]) -> Value {
        let Ok(mut session) = client.lock() else {
            return refusal(&Failure::Unavailable);
        };
        let Session::Ready(server) = &session.session else {
            return session.request(request);
        };
        if !matches!(session.scope, Scope::Configured)
            || session.held_queue.is_some()
            || session.policy_refused
        {
            return session.request(request);
        }
        let (ids, wide, single) = match Action::read(request) {
            Ok((Action::Artwork { id }, None, None)) => (vec![id], false, true),
            Ok((Action::Artworks { ids }, None, None)) => (ids, false, false),
            Ok((Action::Backdrop { id }, None, None)) => (vec![id], true, false),
            other => return session.answer_request(other),
        };
        if server.stopped() {
            return refusal(&Failure::Unavailable);
        }
        if wide && session.catalogue.title(&ids[0]).is_err() {
            return refusal(&Failure::InvalidRequest);
        }
        let mut plans = Vec::new();
        for id in ids {
            if !session.catalogue.allows_artwork(&id) {
                continue;
            }
            if plans.len() == ARTWORK_BATCH || Uuid::parse_str(&id).is_err() {
                return refusal(&Failure::InvalidRequest);
            }
            let Ok(plan) = Picture::new(&session, server, &session.catalogue, id, wide) else {
                return refusal(&Failure::Unavailable);
            };
            plans.push(plan);
        }
        if single && plans.is_empty() {
            return refusal(&Failure::InvalidRequest);
        }
        drop(session);
        let downloads = if let [one] = plans.as_slice() {
            vec![one.fetch()]
        } else {
            std::thread::scope(|scope| {
                let workers: Vec<_> = plans
                    .iter()
                    .map(|plan| std::thread::Builder::new().spawn_scoped(scope, || plan.fetch()))
                    .collect();
                workers
                    .into_iter()
                    .map(|work| work.ok()?.join().ok()?)
                    .collect::<Vec<_>>()
            })
        };
        let Ok(session) = client.lock() else {
            return refusal(&Failure::Unavailable);
        };
        let Session::Ready(server) = &session.session else {
            return refusal(&Failure::Unavailable);
        };
        if !matches!(session.scope, Scope::Configured)
            || session.held_queue.is_some()
            || session.policy_refused
            || plans
                .iter()
                .any(|plan| !plan.matches(server, &session.catalogue))
        {
            return refusal(&Failure::Unavailable);
        }
        let mut images = serde_json::Map::new();
        for (plan, download) in plans.into_iter().zip(downloads) {
            if let Some(data) = download {
                let image = STANDARD.encode(data.finish());
                if single {
                    return json!({"image":image});
                }
                images.insert(plan.id, image.into());
            }
        }
        if single {
            refusal(&Failure::Unavailable)
        } else {
            json!({"images":images})
        }
    }
}
