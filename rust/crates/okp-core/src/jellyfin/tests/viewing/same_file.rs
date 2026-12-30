//! #1787: the place in a film when something else than its video file changes at the server.
use super::*;

/// A file of the film: its ID, when it was changed, and the subtitles beside it.
type File<'a> = (&'a str, Option<&'a str>, &'a [&'a str]);

const ALONE: &[File] = &[("edit", Some("one"), &[])];
const TWO: &[File] = &[("edit", Some("one"), &[]), ("other", Some("two"), &[])];
const RUSSIAN: &[File] = &[("edit", Some("one"), &["rus"])];
const BOTH: &[File] = &[("edit", Some("one"), &["heb", "rus"])];

/// What the version before this one called the file `edit` in its document, taken from there.
const OLD_ALONE: &str = "tmevD2Up16q3nKR1VW3+kkAKKqCyQbeB4uk9V/s6/6g=";
const OLD_TWO: &str = "Ubg0okSISgziPvOiWYsheC2rjr/6xGeNJLsuJakyDI0=";
const OLD_RUSSIAN: &str = "GNgffHWJ/UNZNFOLdFGJJdxqR0hby+r/KV06k/u9OKE=";
const OLD_HEBREW: &str = "xWcD/JucYWAwAK/2XpNne8g/ARI6oXWHOxUr7BuT5bs=";

fn files(all: &[File]) -> (u16, Vec<u8>, &'static str) {
    let ids: Vec<_> = all.iter().map(|(id, ..)| *id).collect();
    let mut reply: Value = serde_json::from_slice(&original(&ids)).unwrap();
    let sources = reply["MediaSources"].as_array_mut().unwrap();
    for (source, (id, changed, beside)) in sources.iter_mut().zip(all) {
        let mut streams = vec![
            json!({"Index":0,"Type":"Video","IsExternal":false,"Codec":"h264"}),
            json!({"Index":1,"Type":"Audio","IsExternal":false,"Codec":"aac","Language":"eng"}),
        ];
        // The server numbers them behind those of the video file.
        for (index, language) in (2..).zip(*beside) {
            streams.push(json!({"Index":index,"Type":"Subtitle","IsExternal":true,
                "Codec":"subrip","Language":language,"Path":format!("/{id}.{language}.srt")}));
        }
        source["MediaStreams"] = streams.into();
        if let Some(changed) = changed {
            source["ETag"] = (*changed).into();
        }
    }
    (200, reply.to_string().into_bytes(), "")
}

fn rows(files: &[File]) -> (u16, Vec<u8>, &'static str) {
    let mut film = movie();
    film["MediaSourceCount"] = files.len().into();
    film["UserData"] = json!({});
    (200, json!({"Items":[film]}).to_string().into_bytes(), "")
}

fn document(dir: &tempfile::TempDir) -> std::path::PathBuf {
    let mut all = dir.path().read_dir().unwrap().map(|it| it.unwrap().path());
    let mut found = all.by_ref().filter(|path| {
        let name = path.file_name().unwrap().to_string_lossy();
        name.starts_with("jellyfin-viewing-v1-")
    });
    let document = found.next().expect("the places are on disk");
    assert!(found.next().is_none());
    document
}

fn places(dir: &tempfile::TempDir) -> Vec<Value> {
    let book: Value = serde_json::from_slice(&std::fs::read(document(dir)).unwrap()).unwrap();
    book["marks"].as_array().unwrap().clone()
}

struct Film {
    dir: tempfile::TempDir,
    client: Jellyfin,
    /// The film once more, after `after` became what the server has.
    again: Value,
    /// What Home says of it.
    home: Value,
}

/// The film is watched to 410 s in the file `edit`, and opened again when the server has the files
/// `after`. `old`: the places were written by the version before this one, under these names.
fn watched(before: &[File], old: &[&str], after: &[File], finished: bool) -> Film {
    let dir = tempfile::tempdir().unwrap();
    let probe = || (206, vec![0], PROBE);
    let (url, _calls) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(before),
        files(before),
        probe(),
        (204, vec![], ""),
        (200, account(1), ""),
        rows(after),
        files(after),
        probe(),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let first = json!({"action":"play","id":ID,"version":"edit"});
    let play = request(&mut client, first);
    request(&mut client, observe(&play["stream"], 400.0, false));
    let mut stop = observe(&play["stream"], 410.0, true);
    stop["finished"] = finished.into();
    assert_eq!(request(&mut client, stop)["saved"], true);
    request(&mut client, json!({"action":"logout"}));
    if !old.is_empty() {
        let path = document(&dir);
        let mut book: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let mark = book["marks"][0].clone();
        let marks = (0..).zip(old).map(|(older, name)| {
            let mut mark = mark.clone();
            mark["revision"] = (*name).into();
            mark["when"] = (mark["when"].as_u64().unwrap() - older).into();
            mark["position"] = (mark["position"].as_f64().unwrap() - older as f64).into();
            mark
        });
        book["marks"] = marks.collect();
        std::fs::write(&path, book.to_string()).unwrap();
    }
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    let shelves = request(&mut client, json!({"action":"history"}))["home"].clone();
    let home = shelves["continuing"][0].clone();
    // As a window does it: with the edition, where the row names one.
    let mut open = json!({"action":"play","id":ID});
    if home["edition"].is_string() {
        open["edition"] = home["edition"].clone();
    }
    let again = request(&mut client, open);
    Film {
        dir,
        client,
        again,
        home,
    }
}

#[test]
fn a_film_goes_on_when_something_beside_its_file_came_or_went() {
    for (what, before, after, old) in [
        ("nothing changed", ALONE, ALONE, &[OLD_ALONE][..]),
        ("nothing changed, two files", TWO, TWO, &[OLD_TWO]),
        ("a second file came", ALONE, TWO, &[OLD_ALONE]),
        ("the second file went", TWO, ALONE, &[OLD_TWO]),
        ("subtitles came", ALONE, RUSSIAN, &[OLD_ALONE]),
        ("two came", ALONE, BOTH, &[OLD_ALONE]),
        ("one more came in front", RUSSIAN, BOTH, &[OLD_RUSSIAN]),
        ("one more came behind", RUSSIAN, BOTH, &[OLD_HEBREW]),
        ("subtitles went", RUSSIAN, ALONE, &[]),
        ("another place is older", ALONE, TWO, &[OLD_ALONE, OLD_TWO]),
    ] {
        for old in [&[][..], old] {
            let what = format!("{what}, written before as {old:?}");
            let mut film = watched(before, old, after, false);
            assert_eq!(film.home["position"], 410.0, "{what}");
            assert!(film.again["versions"].is_null(), "{what}: it asks for one");
            assert_eq!(film.again["resumeAt"], 410.0, "{what}");
            // The file has one place, whatever it was called before.
            let stream = &film.again["stream"];
            request(&mut film.client, observe(stream, 500.0, false));
            request(&mut film.client, observe(stream, 510.0, true));
            let places = places(&film.dir);
            assert_eq!(places.len(), 1, "{what}: {places:?}");
            assert_eq!(places[0]["position"], 510.0, "{what}");
            assert!(places[0]["revision"].as_str().unwrap().starts_with("file:"));
        }
    }
}

#[test]
fn a_place_does_not_go_to_another_file() {
    let replaced: &[File] = &[("edit", Some("later"), &[])];
    let untold: &[File] = &[("edit", None, &[])];
    let two_untold: &[File] = &[("edit", None, &[]), ("other", None, &[])];
    for (what, before, old, after) in [
        ("it was replaced", ALONE, &[][..], replaced),
        ("it was replaced", ALONE, &[OLD_ALONE], replaced),
        // The server does not say when it was changed, so everything has to be the same.
        ("nobody knows", untold, &[], two_untold),
        ("nobody knows now", ALONE, &[], untold),
        // What an older version wrote cannot be found without the subtitles of then.
        ("they went", RUSSIAN, &[OLD_RUSSIAN], ALONE),
    ] {
        let film = watched(before, old, after, false);
        assert!(
            film.again["resumeAt"].as_f64().unwrap_or(0.0) == 0.0,
            "{what}: {}",
            film.again
        );
    }
    let same = watched(untold, &[], untold, false);
    assert_eq!(same.again["resumeAt"], 410.0);
}

#[test]
fn a_file_seen_to_its_end_has_no_older_place_left() {
    let mut film = watched(ALONE, &[OLD_ALONE, OLD_TWO], TWO, false);
    let mut end = observe(&film.again["stream"], 7200.0, true);
    let stream = end["stream"].clone();
    request(&mut film.client, observe(&stream, 7100.0, false));
    end["finished"] = true.into();
    request(&mut film.client, end);
    let left = places(&film.dir);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["finished"], true);

    // Seen to the end by the version before, it begins anew also with subtitles beside it.
    let seen = watched(ALONE, &[OLD_ALONE], RUSSIAN, true);
    assert_eq!(seen.again["resumeAt"], 0.0);
    assert!(seen.home.is_null(), "{}", seen.home);
}

#[test]
fn a_former_name_is_looked_for_among_six_files_beside_the_film_and_no_more() {
    let names = ["a", "b", "c", "d", "e", "f", "g"];
    let six: &[File] = &[("edit", Some("one"), &names[..6])];
    let seven: &[File] = &[("edit", Some("one"), &names)];
    let resumed = |old: &[&str], after| watched(ALONE, old, after, false).again["resumeAt"].clone();
    assert_eq!(resumed(&[OLD_ALONE], six), 410.0);
    assert_eq!(resumed(&[OLD_ALONE], seven), 0.0);
    assert_eq!(
        resumed(&[], seven),
        410.0,
        "its new name says nothing of them"
    );
}

/// The version before this one refuses a document that it does not know in every detail, and then
/// shows and keeps no place at all.
#[test]
fn the_version_before_can_still_read_the_places() {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Mark {
        item: Uuid,
        revision: String,
        when: u64,
        position: f64,
        duration: f64,
        finished: bool,
        preview: Option<f64>,
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    #[allow(dead_code)]
    struct Book {
        identity: String,
        sync: bool,
        marks: Vec<Mark>,
    }
    let film = watched(ALONE, &[], TWO, false);
    let book: Book = serde_json::from_slice(&std::fs::read(document(&film.dir)).unwrap()).unwrap();
    assert_eq!(book.marks.len(), 1);
    assert!(book.marks[0].revision.len() <= 64);
}

#[test]
fn the_page_of_a_film_names_the_version_its_place_is_in() {
    let dir = tempfile::tempdir().unwrap();
    let (url, _calls) = serve_with_headers(vec![
        (200, account(1), ""),
        rows(ALONE),
        files(ALONE),
        (206, vec![0], PROBE),
        files(TWO),
        focus::page(json!([focus::film()])),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let play = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&play["stream"], 400.0, false));
    request(&mut client, observe(&play["stream"], 410.0, true));
    let page = request(&mut client, json!({"action":"details","id":ID}));
    let versions = page["versions"].as_array().expect("the versions");
    let kept: Vec<_> = versions.iter().map(|it| (&it["id"], &it["kept"])).collect();
    assert_eq!(
        kept,
        [
            (&json!("edit"), &json!(true)),
            (&json!("other"), &Value::Null)
        ]
    );
}
