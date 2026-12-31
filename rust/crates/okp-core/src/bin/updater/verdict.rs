//! What this computer has found out about the builds that were offered to it. It is kept apart from the
//! folders of the builds: those come and go.
//!
//! Each build has two files with the name of its digest: one for what its start without a window has said, and
//! one for what has come of its first start, which counts for more. The first is written while a player is
//! open, and the second under the claim or the install lock. So neither can undo the other, whichever is later.
//! There is no lock: a file is replaced as a whole, and nobody waits for an updater that hangs.
//!
//! They are not removed. One is a few bytes, and the build that it speaks of a hundred megabytes.

use super::*;

const FOLDER: &str = "update-verdicts";
const CHECKED: &str = ".checked";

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
        let read = |name: &str| {
            let word = fs::read_to_string(directory.join(FOLDER).join(name)).ok()?;
            Self::of(word.trim())
        };
        Some(sha256)
            .filter(|sha256| is_digest(sha256))
            .and_then(|sha256| {
                // "In vain" is a word of the check, and says nothing here.
                read(sha256)
                    .filter(|known| !matches!(known, Self::InVain(_)))
                    .or_else(|| read(&format!("{sha256}{CHECKED}")))
            })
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

    /// What has come of its first start, or that somebody has asked for one.
    pub fn write(self, directory: &Path, sha256: &str) -> Result<()> {
        self.write_as(directory, sha256, "")
    }

    /// What its start without a window has said. It counts only until there is one of the others.
    pub fn write_checked(self, directory: &Path, sha256: &str) -> Result<()> {
        self.write_as(directory, sha256, CHECKED)
    }

    fn write_as(self, directory: &Path, sha256: &str, kind: &str) -> Result<()> {
        if !is_digest(sha256) {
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
        // It has a name of its own, and goes when this fails.
        let mut file = tempfile::NamedTempFile::new_in(&folder)?;
        file.write_all((word + "\n").as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(folder.join(format!("{sha256}{kind}")))?;
        // A candidate can take the whole computer with it, and its count has to be there after that.
        File::open(&folder)?.sync_all()?;
        Ok(())
    }
}

fn is_digest(name: &str) -> bool {
    name.len() == 64 && name.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUILD: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

    #[test]
    fn a_late_check_does_not_undo_what_has_come_of_a_start() {
        for known in [Verdict::Refused, Verdict::Opened, Verdict::Opening(2)] {
            let root = tempfile::tempdir().unwrap();
            Verdict::InVain(1)
                .write_checked(root.path(), BUILD)
                .unwrap();
            assert_eq!(Verdict::read(root.path(), BUILD), Verdict::InVain(1));
            known.write(root.path(), BUILD).unwrap();
            for late in [Verdict::Passed, Verdict::InVain(2), Verdict::Refused] {
                late.write_checked(root.path(), BUILD).unwrap();
                assert_eq!(Verdict::read(root.path(), BUILD), known);
            }
        }
    }

    #[test]
    fn a_click_is_a_new_chance_for_a_build_that_did_not_start() {
        let root = tempfile::tempdir().unwrap();
        Verdict::Refused.write_checked(root.path(), BUILD).unwrap();
        Verdict::Passed.write(root.path(), BUILD).unwrap();
        assert_eq!(Verdict::read(root.path(), BUILD), Verdict::Passed);
    }

    #[test]
    fn a_start_that_does_not_count_leaves_the_word_to_the_check() {
        let root = tempfile::tempdir().unwrap();
        // What was known had gone when the start began.
        Verdict::InVain(0).write(root.path(), BUILD).unwrap();
        Verdict::Passed.write_checked(root.path(), BUILD).unwrap();
        assert_eq!(Verdict::read(root.path(), BUILD), Verdict::Passed);
    }

    #[test]
    fn many_that_write_at_once_leave_one_whole_verdict_and_nothing_else() {
        let root = tempfile::tempdir().unwrap();
        Verdict::Opened.write(root.path(), BUILD).unwrap();
        std::thread::scope(|scope| {
            for verdict in [Verdict::Opened, Verdict::Refused, Verdict::Opening(1)] {
                let root = &root;
                scope.spawn(move || {
                    for _ in 0..50 {
                        verdict.write(root.path(), BUILD).unwrap();
                        assert_ne!(Verdict::read(root.path(), BUILD), Verdict::InVain(0));
                    }
                });
            }
        });
        assert_eq!(fs::read_dir(root.path().join(FOLDER)).unwrap().count(), 1);
    }

    #[test]
    fn a_verdict_that_cannot_be_written_leaves_nothing_behind() {
        let root = tempfile::tempdir().unwrap();
        fs::create_dir_all(root.path().join(FOLDER).join(BUILD)).unwrap();
        assert!(Verdict::Refused.write(root.path(), BUILD).is_err());
        assert_eq!(fs::read_dir(root.path().join(FOLDER)).unwrap().count(), 1);
        assert!(Verdict::Refused.write(root.path(), "../elsewhere").is_err());
        assert_eq!(
            Verdict::read(root.path(), "../elsewhere"),
            Verdict::InVain(0)
        );
    }
}
