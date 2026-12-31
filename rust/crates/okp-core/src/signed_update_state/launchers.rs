//! The launchers of a managed AppImage. A build that went in at a close is tried by them, so nothing goes
//! in by itself when the viewer starts the player with another one.

use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// The name of the launcher that the player writes when it installs itself.
pub const INSTALLED_NAME: &str = "ok-player-launcher";

/// Runs the managed AppImage the way the in-app updater relaunches it: it marks the run as a
/// managed install (so updates replace the link, not a file in `Downloads`), falls back to
/// extract-and-run where FUSE is unavailable, and holds the shared install lock so an update
/// never swaps the image under a running player.
pub const INSTALLED: &str = include_str!("../../../../../scripts/launch-installed-appimage.sh");

/// The launcher that `scripts/install-linux-appimage.sh` writes.
const OF_THE_SCRIPTS: &str = include_str!("../../../../../scripts/launch-linux-appimage.sh");

struct Launcher {
    path: PathBuf,
    /// What this build has for it.
    current: &'static str,
    /// The SHA-256 of the one that shipped before. Only that one is replaced; any other is the user's own.
    before: &'static str,
}

fn all(root: &Path, home: &Path) -> [Launcher; 2] {
    [
        Launcher {
            path: root.join(INSTALLED_NAME),
            current: INSTALLED,
            before: "a21ca4cd166de1e6d15d6c85a6c8acf6a7b69f318f797221b88734c9d92441f8",
        },
        Launcher {
            path: home.join(".local/bin/ok-player"),
            current: OF_THE_SCRIPTS,
            before: "f39d3fcb518d49b89306f43326f1ede1f3d672ca2fbc1e8ab42e35f870d7a3f8",
        },
    ]
}

/// Whether each start goes through a launcher that tries a build that went in at a close.
pub fn are_current(root: &Path, home: &Path) -> bool {
    let mut some = false;
    for launcher in all(root, home) {
        match fs::read(&launcher.path) {
            Ok(text) if text == launcher.current.as_bytes() => some = true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return false,
        }
    }
    some
}

/// Bring the launchers up to date, and return whether they [`are_current`] then.
pub fn update(root: &Path, home: &Path) -> bool {
    for launcher in all(root, home) {
        let is_older = !launcher.path.is_symlink()
            && fs::read(&launcher.path)
                .is_ok_and(|text| crate::sha256sums::sha256_hex(&text) == launcher.before);
        if is_older && let Err(error) = replace(&launcher.path, launcher.current) {
            eprintln!("Could not bring the launcher up to date: {error}");
        }
    }
    are_current(root, home)
}

fn replace(path: &Path, text: &str) -> io::Result<()> {
    let folder = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let mut new = tempfile::NamedTempFile::new_in(folder)?;
    new.write_all(text.as_bytes())?;
    let mode = fs::Permissions::from_mode(0o755);
    new.as_file().set_permissions(mode)?;
    new.as_file().sync_all()?;
    new.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The launchers as they shipped before this build, which leave the first start unwatched.
    fn before(current: &str) -> String {
        let begin = current.find("# A build that went in").unwrap();
        let end = begin + current[begin..].find("\nfi\n").unwrap() + 4;
        // Nor did they have a limit for an updater that hangs.
        let limit = " --shared --timeout \"${OKP_UPDATER_LIMIT:-90}\" \"$root/.appimage.lock\"";
        let note = "# An updater has this lock while it tries a build, for a minute at most. One that hangs keeps nobody from the player.\n";
        let rest = current[end..]
            .replace(note, "")
            .replace(&format!("        \"$flock\"{limit} -c : || break\n"), "")
            .replace(
                &format!("if command -v flock >/dev/null && flock{limit} -c :; then\n  exec flock --shared \"$root/.appimage.lock\" \"$root/OK-Player.AppImage\" \"$@\"\nfi\nexec \"$root"),
                "exec flock --shared \"$root/.appimage.lock\" \"$root",
            );
        format!("{}{rest}", &current[..begin])
    }

    #[test]
    fn the_launchers_that_shipped_before_are_replaced_and_no_others() {
        let folder = tempfile::tempdir().unwrap();
        let (root, home) = (folder.path().join("data"), folder.path().join("home"));
        let both = all(&root, &home);
        for launcher in &both {
            fs::create_dir_all(launcher.path.parent().unwrap()).unwrap();
        }
        assert!(!update(&root, &home), "there is none");
        for launcher in &both {
            fs::write(&launcher.path, before(launcher.current)).unwrap();
            assert!(!are_current(&root, &home));
            assert!(update(&root, &home));
            assert!(are_current(&root, &home));
            assert_eq!(
                fs::read_to_string(&launcher.path).unwrap(),
                launcher.current
            );
            let mode = fs::metadata(&launcher.path).unwrap().permissions().mode();
            assert_ne!(mode & 0o111, 0);
        }
        // One that the user wrote stays, and starts whatever it likes unwatched.
        let own = "#!/bin/sh\nexec player\n";
        fs::write(&both[1].path, own).unwrap();
        assert!(!update(&root, &home));
        assert_eq!(fs::read_to_string(&both[1].path).unwrap(), own);
    }
}
