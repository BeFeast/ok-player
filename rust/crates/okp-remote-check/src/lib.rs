//! Both ends of the phone remote for checks, see `docs/remote-protocol.md`: a
//! player that can misbehave, to check a phone app, and a phone that can cheat,
//! to check a player. Never part of a package.
//!
//! What they pair is worth nothing, so the files they keep hold the keys openly.
//! Only the code on the player's "screen" is ever printed.
mod http;
pub mod phone;
pub mod player;
mod signed;
mod tls;

/// Whole or not at all, and only for this user to read.
fn save(path: &std::path::Path, value: &impl serde::Serialize) -> std::io::Result<()> {
    let mut name = path.file_name().unwrap_or_default().to_owned();
    name.push(".new");
    let new = path.with_file_name(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    serde_json::to_writer(options.open(&new)?, value)?;
    std::fs::rename(new, path)
}
