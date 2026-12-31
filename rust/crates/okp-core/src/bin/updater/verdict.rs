//! What this computer has found out about the builds that were offered to it: a file for each, with the name
//! of its digest. It is kept apart from the folders of the builds: those come and go.
//!
//! There is no lock. A file is replaced as a whole, and no other build is in it. So nobody waits for an
//! updater that hangs, and what has come of a start is never lost to one.

use super::*;

const FOLDER: &str = "update-verdicts";
/// More than the channel can still offer.
const KEPT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    /// So often its start without a window could not be judged.
    InVain(u8),
    /// It starts without a window.
    Passed,
    /// So many of its first starts with a window have begun and never came to an end.
    Opening(u8),
    /// It has opened its window here.
    Opened,
    /// It does not start or does not open here. Only Install & Relaunch asks for it again.
    Refused,
}

impl Verdict {
    /// Of starts without a window that could not be judged.
    const MOST: u8 = 3;

    pub fn read(directory: &Path, sha256: &str) -> Self {
        fs::read_to_string(directory.join(FOLDER).join(sha256))
            .ok()
            .and_then(|word| Self::of(word.trim()))
            .unwrap_or(Self::InVain(0))
    }

    fn of(word: &str) -> Option<Self> {
        let count = |name: &str| word.strip_prefix(name)?.parse().ok();
        Some(match word {
            "passed" => Self::Passed,
            "opened" => Self::Opened,
            "refused" => Self::Refused,
            _ => match count("opening-") {
                Some(times) => Self::Opening(times),
                None => Self::InVain(count("in-vain-")?),
            },
        })
    }

    /// It has got through a start without a window, and nothing speaks against one with it.
    pub fn may_open(self) -> bool {
        matches!(self, Self::Passed | Self::Opening(_))
    }

    pub fn once_more_in_vain(self) -> Self {
        match self {
            Self::InVain(count) if count + 1 < Self::MOST => Self::InVain(count + 1),
            _ => Self::Refused,
        }
    }

    pub fn write(self, directory: &Path, sha256: &str) -> Result<()> {
        if sha256.len() != 64 || !sha256.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err("This is no SHA-256.".into());
        }
        let word = match self {
            Self::InVain(count) => format!("in-vain-{count}"),
            Self::Passed => "passed".to_owned(),
            Self::Opening(times) => format!("opening-{times}"),
            Self::Opened => "opened".to_owned(),
            Self::Refused => "refused".to_owned(),
        };
        let folder = directory.join(FOLDER);
        match fs::DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => File::open(directory)?.sync_all()?,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        // One that is cut off in the middle is written over by the next.
        let new = folder.join(format!("{sha256}.new"));
        let mut file = File::create(&new)?;
        file.write_all((word + "\n").as_bytes())?;
        file.sync_all()?;
        fs::rename(new, folder.join(sha256))?;
        // A candidate can take the whole computer with it, and its count has to be there after that.
        File::open(&folder)?.sync_all()?;
        remove_oldest(&folder);
        Ok(())
    }
}

fn remove_oldest(folder: &Path) {
    let mut files: Vec<_> = fs::read_dir(folder)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let entry = entry.ok()?;
            Some((entry.metadata().ok()?.modified().ok()?, entry.path()))
        })
        .collect();
    files.sort();
    for (_, old) in files.iter().take(files.len().saturating_sub(KEPT)) {
        let _ = fs::remove_file(old);
    }
}
