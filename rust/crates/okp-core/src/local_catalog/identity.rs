//! Compare the entire selected file with one immutable, length-checked
//! original. The proof is process-local. File names, sample hashes, duration
//! and provider IDs never establish that two time lines are the same.
use crate::media_formats;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, PartialEq, Eq)]
struct Revision {
    size: u64,
    modified: SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
}

impl Revision {
    fn read(meta: fs::Metadata) -> io::Result<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        if !meta.is_file() || meta.len() == 0 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(Self {
            size: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
        })
    }
}

/// Issued only after complete comparison. Neither the local path nor a
/// content fingerprint belongs in a request to a media server.
#[derive(Clone)]
pub(crate) struct VerifiedFile {
    path: PathBuf,
    revision: Revision,
}

impl VerifiedFile {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn unchanged(&self) -> bool {
        fs::symlink_metadata(&self.path)
            .and_then(Revision::read)
            .is_ok_and(|current| current == self.revision)
    }
}

/// Read both sides incrementally. A caller can cancel by dropping this object.
pub(crate) struct FileComparison {
    file: File,
    path: PathBuf,
    revision: Revision,
    local: Sha256,
    remote: Sha256,
    pub(crate) checked: u64,
}

impl FileComparison {
    pub(crate) fn start(path: &Path, size: u64) -> io::Result<Option<Self>> {
        if !path.is_absolute() || !media_formats::is_media(path) || media_formats::is_audio(path) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let revision = Revision::read(fs::symlink_metadata(path)?)?;
        if revision.size != size {
            return Ok(None);
        }
        let mut options = File::options();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = options.open(path)?;
        if Revision::read(file.metadata()?)? != revision {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Some(Self {
            file,
            path: path.to_owned(),
            revision,
            local: Sha256::new(),
            remote: Sha256::new(),
            checked: 0,
        }))
    }

    pub(crate) fn push(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.is_empty() || bytes.len() as u64 > self.revision.size - self.checked {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let mut buf = [0; 64 * 1024];
        for part in bytes.chunks(buf.len()) {
            self.file.read_exact(&mut buf[..part.len()])?;
            self.local.update(&buf[..part.len()]);
        }
        self.remote.update(bytes);
        self.checked += bytes.len() as u64;
        Ok(())
    }

    pub(crate) fn finish(self) -> io::Result<Option<VerifiedFile>> {
        if self.checked != self.revision.size
            || Revision::read(self.file.metadata()?)? != self.revision
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let proof = VerifiedFile {
            path: self.path,
            revision: self.revision,
        };
        if !proof.unchanged() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((self.local.finalize() == self.remote.finalize()).then_some(proof))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proof_requires_every_byte_and_expires_on_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("movie.mkv");
        let bytes = vec![8_u8; 1024 * 1024 + 1];
        fs::write(&path, &bytes).unwrap();
        let open = || {
            FileComparison::start(&path, bytes.len() as u64)
                .unwrap()
                .unwrap()
        };
        assert!(FileComparison::start(&path, 7).unwrap().is_none());
        let mut partial = open();
        partial.push(&bytes[..64]).unwrap();
        assert!(partial.finish().is_err());

        let mut different = bytes.clone();
        different[200_000] ^= 1; // Outside start, middle and end sample regions.
        let mut mismatch = open();
        mismatch.push(&different).unwrap();
        assert!(mismatch.finish().unwrap().is_none());

        let mut exact = open();
        for part in bytes.chunks(93_473) {
            exact.push(part).unwrap();
        }
        let proof = exact.finish().unwrap().unwrap();
        assert_eq!(proof.path(), path);
        assert!(proof.unchanged());
        let mut replaced = open();
        replaced.push(&bytes).unwrap();
        fs::rename(&path, dir.path().join("old.mkv")).unwrap();
        fs::write(&path, different).unwrap();
        assert!(replaced.finish().is_err());
        assert!(!proof.unchanged());
    }
}
