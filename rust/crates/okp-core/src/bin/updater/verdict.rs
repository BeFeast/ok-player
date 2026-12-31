//! What this computer has found out about the builds that were offered to it, each by its digest. It is
//! kept apart from the folders of the builds: those come and go.

use super::*;

const FILE: &str = "update-verdicts";
/// More than the channel can still offer.
const KEPT: usize = 64;
const LIMIT: Duration = Duration::from_secs(5);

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
        let known = fs::read_to_string(directory.join(FILE)).unwrap_or_default();
        let mut lines = known.lines().filter_map(|line| line.split_once(' '));
        let word = lines.find(|(digest, _)| *digest == sha256);
        word.and_then(|(_, word)| Self::of(word))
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
        let word = match self {
            Self::InVain(count) => format!("in-vain-{count}"),
            Self::Passed => "passed".to_owned(),
            Self::Opening(times) => format!("opening-{times}"),
            Self::Opened => "opened".to_owned(),
            Self::Refused => "refused".to_owned(),
        };
        // It is held for a moment only. A click waits here, so one that hangs with it is not waited for.
        let _lock = install_lock_within(&directory.join(".verdicts.lock"), LIMIT)
            .map_err(|error| format!("update-verdicts is not free: {error}"))?;
        let known = fs::read_to_string(directory.join(FILE)).unwrap_or_default();
        let others = known.lines().filter(|line| !line.starts_with(sha256));
        let mut lines: Vec<_> = others.map(str::to_owned).collect();
        lines.push(format!("{sha256} {word}"));
        lines.drain(..lines.len().saturating_sub(KEPT));
        // One that is cut off in the middle is written over by the next.
        let new = directory.join(format!("{FILE}.new"));
        let mut file = File::create(&new)?;
        file.write_all((lines.join("\n") + "\n").as_bytes())?;
        file.sync_all()?;
        fs::rename(new, directory.join(FILE))?;
        // A candidate can take the whole computer with it, and its count has to be there after that.
        File::open(directory)?.sync_all()?;
        Ok(())
    }
}
