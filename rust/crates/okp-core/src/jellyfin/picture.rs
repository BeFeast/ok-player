//! Fetch a listed picture without holding a playback or browsing turn across the network.
use super::{
    ARTWORK_BATCH, Action, Catalogue, Failure, Jellyfin, Scope, Server, Session, Visibility,
    download_artwork, posters, refusal,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::sync::{Arc, Condvar, Mutex};
use uuid::Uuid;

// A burst of covers must leave a slot for the focused title. Neither wait holds a client.
static COVERS: Pool = Pool::new(ARTWORK_BATCH);
static BACKDROPS: Pool = Pool::new(1);

struct Pool {
    available: Mutex<usize>,
    free: Condvar,
}

impl Pool {
    const fn new(size: usize) -> Self {
        Self {
            available: Mutex::new(size),
            free: Condvar::new(),
        }
    }

    fn take(&self) -> Permit<'_> {
        let active = self.available.lock().unwrap_or_else(|e| e.into_inner());
        let mut count = self
            .free
            .wait_while(active, |n| *n == 0)
            .unwrap_or_else(|e| e.into_inner());
        *count -= 1;
        Permit(self)
    }
}

struct Permit<'a>(&'a Pool);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.available.lock().unwrap_or_else(|e| e.into_inner()) += 1;
        self.0.free.notify_one();
    }
}

#[derive(PartialEq)]
struct Version {
    source: Option<String>,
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
            source: row
                .and_then(|r| r["coverSource"].as_str())
                .map(str::to_owned),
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

    pub(super) fn same_session(&self, server: &Arc<Server>) -> bool {
        !server.stopped()
            && Arc::ptr_eq(server, &self.server)
            && server
                .visibility()
                .is_ok_and(|p| Arc::ptr_eq(&p, &self.policy))
    }

    pub(super) fn matches(&self, server: &Arc<Server>, catalogue: &Catalogue) -> bool {
        self.same_session(server)
            && catalogue.allows_artwork(&self.id)
            && (!self.wide || catalogue.title(&self.id).is_ok())
            && self.version == Version::of(catalogue, &self.id, self.wide)
    }

    pub(crate) fn fetch(&self) -> Result<Download, super::remote::RemoteFailure> {
        use super::remote::RemoteFailure;

        let _permit = if self.wide {
            BACKDROPS.take()
        } else {
            COVERS.take()
        };
        if self.server.stopped() || !Arc::ptr_eq(&self.server.visibility()?, &self.policy) {
            return Err(RemoteFailure::Unknown);
        }
        let path = self
            .cache
            .as_ref()
            .and_then(|cache| cache.path(&self.id, self.version.tag.as_deref()?).ok());
        if let Some(bytes) = path.as_deref().and_then(posters::read) {
            return Ok(Download { bytes, write: None });
        }
        let source = self.version.source.as_deref().unwrap_or(&self.id);
        let bytes = download_artwork(&self.server, source, self.version.kind, self.wide).map_err(
            |error| match error {
                Failure::Unavailable | Failure::RateLimited => RemoteFailure::from(error),
                _ => RemoteFailure::Unknown,
            },
        )?;
        Ok(Download { bytes, write: path })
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
        Self::shared_request_in_session(client, request, false)
    }

    /// The same for a request of a private session: see [`Self::request_in_session`].
    #[must_use]
    pub fn shared_request_in_session(
        client: &Mutex<Self>,
        request: &[u8],
        private: bool,
    ) -> Value {
        let Ok(mut session) = client.lock() else {
            return refusal(&Failure::Unavailable);
        };
        let Session::Ready(server) = &session.session else {
            return session.request_in_session(request, private);
        };
        if !matches!(session.scope, Scope::Configured)
            || session.held_queue.is_some()
            || session.policy_refused
        {
            return session.request_in_session(request, private);
        }
        let (ids, wide, single) = match Action::read(request) {
            Ok((Action::Artwork { id }, None, None)) => (vec![id], false, true),
            Ok((Action::Artworks { ids }, None, None)) => (ids, false, false),
            Ok((Action::Backdrop { id }, None, None)) => (vec![id], true, false),
            other => return session.answer_request(other, private),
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
            vec![one.fetch().ok()]
        } else {
            std::thread::scope(|scope| {
                let workers: Vec<_> = plans
                    .iter()
                    .map(|plan| {
                        std::thread::Builder::new().spawn_scoped(scope, || plan.fetch().ok())
                    })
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
            || plans.iter().any(|plan| !plan.same_session(server))
        {
            return refusal(&Failure::Unavailable);
        }
        let mut images = serde_json::Map::new();
        for (plan, download) in plans.into_iter().zip(downloads) {
            // A refresh can replace one row while its neighbours still have valid covers.
            if let Some(data) = download
                && plan.matches(server, &session.catalogue)
            {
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
