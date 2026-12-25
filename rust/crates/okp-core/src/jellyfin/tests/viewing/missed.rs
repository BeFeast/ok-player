//! A checkpoint that cannot be kept must not end the tracking of the film (#1572).
use super::*;
use std::fs;
use std::path::{Path, PathBuf};

/// The film plays with a known place at 3120 seconds. Nothing is shared.
fn playing(dir: &Path) -> (Jellyfin, Value) {
    let (url, _) = serve_with_headers(vec![
        (200, account(1), ""),
        (200, page(), ""),
        (200, original(&["edit"]), ""),
        (206, vec![0], PROBE),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    let policy = json!({"action":"visibility","show_adult":true,"private_libraries":[],
        "viewing":{"directory":dir},"private_session":false});
    assert_eq!(request(&mut client, policy)["writable"], true);
    request(&mut client, json!({"action":"history"}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(play["resumeAt"], 3120.0);
    (client, play["stream"].clone())
}

/// The folder of the history is gone for a while, like a network drive.
struct Unreachable(PathBuf, PathBuf);

impl Unreachable {
    fn new(dir: &Path) -> Self {
        let away = dir.with_extension("away");
        fs::rename(dir, &away).unwrap();
        Self(dir.to_owned(), away)
    }

    fn back(self) {
        fs::rename(&self.1, &self.0).unwrap();
    }
}

fn saved_place(dir: &Path) -> f64 {
    let file = fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|kind| kind == "json"))
        .expect("a saved history");
    let book: Value = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    book["marks"][0]["position"].as_f64().unwrap()
}

#[test]
fn a_write_that_fails_once_does_not_lose_the_rest_of_the_film() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("viewing");
    fs::create_dir(&dir).unwrap();
    let (mut client, stream) = playing(&dir);

    let gone = Unreachable::new(&dir);
    let missed = request(&mut client, observe(&stream, 3320.0, false));
    assert!(missed["error"].is_string(), "{missed}");
    assert_eq!(missed["watching"], true);
    assert!(missed["saved"].is_null());
    gone.back();

    let mut pause = observe(&stream, 3340.0, false);
    pause["playing"] = false.into();
    let paused = request(&mut client, pause);
    assert_eq!(paused["saved"], true, "{paused}");
    assert_eq!(saved_place(&dir), 3340.0);
    let stopped = request(&mut client, observe(&stream, 3350.0, true));
    assert_eq!(stopped["saved"], true, "{stopped}");
    assert_eq!(saved_place(&dir), 3350.0);
}

#[test]
fn the_stop_saves_the_place_after_the_last_checkpoint_failed() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("viewing");
    fs::create_dir(&dir).unwrap();
    let (mut client, stream) = playing(&dir);

    let gone = Unreachable::new(&dir);
    assert_eq!(
        request(&mut client, observe(&stream, 3320.0, false))["watching"],
        true
    );
    gone.back();

    let stopped = request(&mut client, observe(&stream, 3321.0, true));
    assert_eq!(stopped["saved"], true, "{stopped}");
    assert_eq!(saved_place(&dir), 3321.0);
}

#[test]
fn a_stop_that_fails_is_reported_and_ends_the_film() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("viewing");
    fs::create_dir(&dir).unwrap();
    let (mut client, stream) = playing(&dir);
    assert_eq!(
        request(&mut client, observe(&stream, 3320.0, false))["saved"],
        true
    );

    let gone = Unreachable::new(&dir);
    let stopped = request(&mut client, observe(&stream, 3330.0, true));
    assert!(stopped["error"].is_string(), "{stopped}");
    assert!(stopped["watching"].is_null());
    gone.back();

    assert_eq!(saved_place(&dir), 3320.0);
    let late = request(&mut client, observe(&stream, 3331.0, false));
    assert!(late["error"].is_string());
    assert!(late["watching"].is_null());
    assert_eq!(late["unknown"], true, "it is nobody's by now");
}

#[test]
fn a_length_that_is_too_short_at_first_does_not_lose_the_film() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("viewing");
    fs::create_dir(&dir).unwrap();
    let (mut client, stream) = playing(&dir);

    // The kept place, 3120, lies behind this end.
    let mut early = observe(&stream, 10.0, false);
    early["duration"] = 3000.0.into();
    let missed = request(&mut client, early);
    assert!(missed["error"].is_string(), "{missed}");
    assert_eq!(missed["watching"], true);

    let saved = request(&mut client, observe(&stream, 3320.0, false));
    assert_eq!(saved["saved"], true, "{saved}");
    assert_eq!(saved_place(&dir), 3320.0);
}
