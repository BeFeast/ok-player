//! The player's identity and its paired phones, kept in the shell's config
//! directory. Tokens are stored only as SHA-256 digests.
use serde::{Deserialize, Serialize};
use std::fs::{self, File, TryLockError};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const FILE: &str = "phones.json";
const LOCK: &str = "lock";
const VERSION: u32 = 1;
const MAX_PHONES: usize = 64;
/// `last_seen` is a hint for people. A phone asks every second, and the file
/// must not be written that often.
const SEEN_STEP: u64 = 10 * 60;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairedPhone {
    pub id: String,
    pub name: String,
    /// Unix seconds.
    pub created: u64,
    /// Unix seconds, exact to about ten minutes.
    pub last_seen: u64,
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredPhone {
    #[serde(flatten)]
    phone: PairedPhone,
    token_sha256: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Document {
    version: u32,
    id: String,
    phones: Vec<StoredPhone>,
}

/// One per settings profile. It holds a lock file for its lifetime, so a second
/// player process with the same settings finds out instead of answering with
/// the same identity and overwriting the list.
pub struct RemoteProfile {
    path: PathBuf,
    document: Mutex<Document>,
    _lock: ProfileLock,
}

struct ProfileLock(File);

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // A process that the player starts just now holds a copy of this file until it
        // runs its own program. Closing ours would leave the lock with that copy.
        let _ = self.0.unlock();
    }
}

#[derive(Debug)]
pub enum ProfileError {
    /// Another player process uses this profile.
    InUse,
    Io(io::Error),
}

impl From<io::Error> for ProfileError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl std::fmt::Display for ProfileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InUse => f.write_str("Another OK Player with the same settings is running."),
            Self::Io(error) => write!(f, "Could not open the list of paired phones: {error}"),
        }
    }
}

impl std::error::Error for ProfileError {}

impl RemoteProfile {
    /// Whether a profile was ever made here. A shell can ask before it opens
    /// one, so that looking at Settings writes nothing.
    pub fn exists(directory: &Path) -> bool {
        directory.join(FILE).is_file()
    }

    pub fn open(directory: &Path) -> Result<Self, ProfileError> {
        create_private_directory(directory)?;
        let lock = private_file(&directory.join(LOCK))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => return Err(ProfileError::InUse),
            Err(TryLockError::Error(error)) => return Err(error.into()),
        }
        let lock = ProfileLock(lock);
        let path = directory.join(FILE);
        let stored = match fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<Document>(&bytes) {
                Ok(document) if document.version == VERSION && !document.id.is_empty() => {
                    Some(document)
                }
                // Keep what cannot be read. Phones then pair again.
                _ => {
                    fs::rename(&path, directory.join("phones.unreadable.json"))?;
                    None
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.into()),
        };
        let fresh = stored.is_none();
        let document = stored.unwrap_or_else(|| Document {
            version: VERSION,
            id: Uuid::new_v4().to_string(),
            phones: Vec::new(),
        });
        if fresh {
            save(&path, &document)?;
        }
        Ok(Self {
            path,
            document: Mutex::new(document),
            _lock: lock,
        })
    }

    /// Random, made once.
    pub fn player_id(&self) -> String {
        self.lock().id.clone()
    }

    /// In the order they were paired.
    pub fn phones(&self) -> Vec<PairedPhone> {
        self.lock()
            .phones
            .iter()
            .map(|stored| stored.phone.clone())
            .collect()
    }

    /// The phone loses access at once, even if the file cannot be written.
    pub fn remove(&self, id: &str) -> io::Result<bool> {
        let mut document = self.lock();
        let before = document.phones.len();
        document.phones.retain(|stored| stored.phone.id != id);
        if document.phones.len() == before {
            return Ok(false);
        }
        save(&self.path, &document)?;
        Ok(true)
    }

    /// Pairing again replaces the phone's earlier token.
    pub(super) fn add(&self, id: &str, name: &str, token: &str) -> io::Result<()> {
        let now = unix_now();
        let mut document = self.lock();
        let mut next = document.clone();
        next.phones.retain(|stored| stored.phone.id != id);
        if next.phones.len() >= MAX_PHONES
            && let Some(oldest) = next
                .phones
                .iter()
                .enumerate()
                .min_by_key(|(_, stored)| stored.phone.last_seen)
                .map(|(index, _)| index)
        {
            next.phones.remove(oldest);
        }
        next.phones.push(StoredPhone {
            phone: PairedPhone {
                id: id.to_owned(),
                name: name.to_owned(),
                created: now,
                last_seen: now,
            },
            token_sha256: digest(token),
        });
        // A token that would not survive a restart is not handed out.
        save(&self.path, &next)?;
        *document = next;
        Ok(())
    }

    /// The phone `id`, if `signed` accepts its key: the token's SHA-256.
    pub(super) fn verify(&self, id: &str, signed: impl Fn(&[u8]) -> bool) -> Option<String> {
        self.find(|stored| {
            stored.phone.id == id && unhex(&stored.token_sha256).is_some_and(|key| signed(&key))
        })
    }

    fn find(&self, matches: impl Fn(&StoredPhone) -> bool) -> Option<String> {
        let now = unix_now();
        let mut document = self.lock();
        // Look at every entry, whichever one matches.
        let mut found = None;
        for (index, stored) in document.phones.iter().enumerate() {
            if matches(stored) {
                found = Some(index);
            }
        }
        let phone = &mut document.phones[found?].phone;
        let id = phone.id.clone();
        if now.abs_diff(phone.last_seen) >= SEEN_STEP {
            phone.last_seen = now;
            // Only a hint: a full disk must not lock the phone out.
            let _ = save(&self.path, &document);
        }
        Some(id)
    }

    fn lock(&self) -> MutexGuard<'_, Document> {
        self.document.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn digest(token: &str) -> String {
    crate::sha256sums::sha256_hex(token.as_bytes())
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let digits: Option<Vec<_>> = text.chars().map(|digit| digit.to_digit(16)).collect();
    let digits = digits.filter(|digits| digits.len() == 64)?;
    Some(
        digits
            .chunks(2)
            .map(|pair| (pair[0] * 16 + pair[1]) as u8)
            .collect(),
    )
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn create_private_directory(directory: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(directory)?;
    #[cfg(unix)]
    fs::set_permissions(
        directory,
        std::os::unix::fs::PermissionsExt::from_mode(0o700),
    )?;
    Ok(())
}

fn private_file(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// `NamedTempFile` is readable by its owner only, and the rename keeps that.
fn save(path: &Path, document: &Document) -> io::Result<()> {
    let directory = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(&serde_json::to_vec_pretty(document)?)?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whether `token` is the one kept for the phone `id`.
    fn takes(profile: &RemoteProfile, id: &str, token: &str) -> bool {
        let key = unhex(&digest(token)).unwrap();
        profile.verify(id, |kept| kept == &key[..]).as_deref() == Some(id)
    }

    #[test]
    fn phones_survive_a_restart_as_digests_only() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("remote");
        assert!(!RemoteProfile::exists(&directory));
        let profile = RemoteProfile::open(&directory).unwrap();
        let id = profile.player_id();
        profile.add("one", "Phone", "secret-token").unwrap();
        profile.add("two", "Tablet", "other-token").unwrap();
        assert!(takes(&profile, "one", "secret-token"));
        assert!(!takes(&profile, "one", "wrong"));
        assert!(!takes(&profile, "two", "secret-token"));
        let text = fs::read_to_string(directory.join(FILE)).unwrap();
        assert!(!text.contains("secret-token"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| path.metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&directory), 0o700);
            assert_eq!(mode(&directory.join(FILE)), 0o600);
            assert_eq!(mode(&directory.join(LOCK)), 0o600);
        }
        drop(profile);

        let profile = RemoteProfile::open(&directory).unwrap();
        assert_eq!(profile.player_id(), id);
        assert_eq!(profile.phones().len(), 2);
        profile.add("one", "Phone", "new-token").unwrap();
        assert!(!takes(&profile, "one", "secret-token"));
        assert!(takes(&profile, "one", "new-token"));
        assert!(profile.remove("one").unwrap());
        assert!(!profile.remove("one").unwrap());
        assert!(!takes(&profile, "one", "new-token"));
        assert_eq!(profile.phones()[0].name, "Tablet");
    }

    #[test]
    fn a_second_process_learns_that_the_profile_is_taken() {
        let root = tempfile::tempdir().unwrap();
        let first = RemoteProfile::open(root.path()).unwrap();
        assert!(matches!(
            RemoteProfile::open(root.path()),
            Err(ProfileError::InUse)
        ));
        drop(first);
        assert!(RemoteProfile::open(root.path()).is_ok());
    }

    #[test]
    fn a_process_that_starts_meanwhile_does_not_keep_the_profile_taken() {
        let root = tempfile::tempdir().unwrap();
        let profile = RemoteProfile::open(root.path()).unwrap();
        // What such a process inherits: another handle to the same open file.
        let _inherited = profile._lock.0.try_clone().unwrap();
        drop(profile);
        assert!(RemoteProfile::open(root.path()).is_ok());
    }

    #[test]
    fn an_unreadable_list_is_kept_aside_and_nobody_gets_in() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join(FILE), b"{\"version\":1,").unwrap();
        let profile = RemoteProfile::open(root.path()).unwrap();
        assert!(profile.phones().is_empty());
        assert!(root.path().join("phones.unreadable.json").is_file());
    }
}
