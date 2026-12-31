//! What a player tells the updater that waits for its first window. The updater of one build reads what
//! a later one writes, so these words stay as they are.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::Path;

/// The file that is to have the answer.
pub const ANSWER: &str = "OKP_UPDATE_RESTART_RECEIPT";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Answer<'a> {
    /// The window has opened.
    Opened { build: &'a str, source: &'a str },
    /// Another player was open, and has the files now.
    HandedOver,
    /// No build could open a window here.
    NoDisplay,
}

impl Answer<'_> {
    fn text(self) -> String {
        match self {
            Self::Opened { build, source } => format!("{build}\n{source}\n"),
            Self::HandedOver => "handed over\n".to_owned(),
            Self::NoDisplay => "no display\n".to_owned(),
        }
    }

    pub fn is_in(self, file: &Path) -> bool {
        fs::read_to_string(file).is_ok_and(|said| said == self.text())
    }

    /// The file has the whole answer or is not there, so a full disk is no answer and can be tried again.
    pub fn write(self, file: &Path) -> io::Result<()> {
        let mut new = file.as_os_str().to_owned();
        new.push(".new");
        let written = File::create(&new)
            .and_then(|mut file| file.write_all(self.text().as_bytes()))
            .and_then(|()| fs::rename(&new, file));
        if written.is_err() {
            let _ = fs::remove_file(new);
        }
        written
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_that_could_not_be_written_can_be_given_again() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("started");
        let opened = Answer::Opened {
            build: "185",
            source: "abc",
        };
        // A folder in its way, as a full disk would be.
        fs::create_dir(folder.path().join("started.new")).unwrap();
        assert!(opened.write(&file).is_err());
        assert!(!file.exists());
        fs::remove_dir(folder.path().join("started.new")).unwrap();
        opened.write(&file).unwrap();
        assert!(opened.is_in(&file));
        assert!(!Answer::NoDisplay.is_in(&file));
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}
