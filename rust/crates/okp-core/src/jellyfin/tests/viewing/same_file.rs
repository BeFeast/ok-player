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
    watched_then(before, after, finished, |book| {
        if old.is_empty() {
            return;
        }
        let mark = book["marks"][0].clone();
        let marks = (0..).zip(old).map(|(older, name)| {
            let mut mark = mark.clone();
            mark["revision"] = (*name).into();
            mark["when"] = (mark["when"].as_u64().unwrap() - older).into();
            mark["position"] = (mark["position"].as_f64().unwrap() - older as f64).into();
            mark
        });
        book["marks"] = marks.collect();
    })
}

/// The same, with `edit` done to the document in between.
fn watched_then(
    before: &[File],
    after: &[File],
    finished: bool,
    edit: impl Fn(&mut Value),
) -> Film {
    let dir = tempfile::tempdir().unwrap();
    let probe = || (206, vec![0], PROBE);
    let asks = after.len() > 1 && before[0].1.is_none();
    let mut answers = vec![
        (200, account(1), ""),
        rows(before),
        files(before),
        probe(),
        (204, vec![], ""),
        (200, account(1), ""),
        rows(after),
        files(after),
    ];
    if asks {
        answers.push(files(after)); // which one, and nothing is probed until then
    }
    answers.push(probe());
    let (url, _calls) = serve_with_headers(answers);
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
    let path = document(&dir);
    let mut book: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    edit(&mut book);
    std::fs::write(&path, book.to_string()).unwrap();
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
            let name = places[0]["revision"].as_str().unwrap();
            let alone = after.len() == 1;
            assert!(
                name.starts_with(if alone { "file:" } else { "files:" }),
                "{what}"
            );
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
        let mut again = film.again.clone();
        if after.len() > 1 {
            assert_eq!(again["versions"].as_array().unwrap().len(), 2, "{what}");
            let mut client = film.client;
            again = request(
                &mut client,
                json!({"action":"play","id":ID,"version":"edit"}),
            );
        }
        assert_eq!(again["resumeAt"], 0.0, "{what}: {again}");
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

/// What another device left at the server: the place of the title, later than any kept here.
fn elsewhere(position: u64) -> Value {
    let mut data = progress(position);
    data["LastPlayedDate"] = "2999-01-01T00:00:00Z".into();
    data
}

/// The film is watched to 410 s in `edit`, with sharing agreed to. Then the server has `after`, and
/// a place of 1800 s from another device. Returns where the film goes on, and whether the server
/// hears of what is watched then.
/// `told`: what is expected of the second. The server here gives exactly the answers that takes.
fn after_another_device(
    before: &[File],
    old: Option<&str>,
    after: &[File],
    told: bool,
) -> (Value, bool) {
    let dir = tempfile::tempdir().unwrap();
    let probe = || (206, vec![0], PROBE);
    let data = || (200, elsewhere(1800).to_string().into_bytes(), "");
    let mut film = movie();
    film["UserData"] = elsewhere(1800);
    let page = || (200, json!({"Items":[film]}).to_string().into_bytes(), "");
    let mut answers = vec![
        (200, account(1), ""),
        rows(before),
        files(before),
        probe(),
        (204, vec![], ""),
        (200, account(1), ""),
        page(),
        files(after),
        probe(),
        data(),
    ];
    if told {
        answers.extend([files(after), data(), (204, vec![], "")]);
    }
    let (url, calls) = serve_with_headers(answers);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let first = json!({"action":"play","id":ID,"version":"edit"});
    let play = request(&mut client, first);
    request(&mut client, observe(&play["stream"], 400.0, false));
    request(&mut client, observe(&play["stream"], 410.0, true));
    request(&mut client, json!({"action":"logout"}));
    if let Some(old) = old {
        let path = document(&dir);
        let mut book: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        book["marks"][0]["revision"] = old.into();
        std::fs::write(&path, book.to_string()).unwrap();
    }
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    let agreed = request(&mut client, json!({"action":"consent","enabled":true}));
    assert_eq!(agreed["sync"], true);
    request(&mut client, json!({"action":"recent","browse":true}));
    let again = request(&mut client, json!({"action":"play","id":ID}));
    request(&mut client, observe(&again["stream"], 1900.0, false));
    request(&mut client, observe(&again["stream"], 1910.0, true));
    let calls = calls.join().unwrap();
    let told = calls.iter().any(|call| call.line.contains("Playing/"));
    (again["resumeAt"].clone(), told)
}

#[test]
fn the_place_of_the_server_can_be_one_in_a_version_that_went() {
    for old in [None, Some(OLD_TWO)] {
        let (place, told) = after_another_device(TWO, old, ALONE, false);
        assert_eq!(
            place, 410.0,
            "{old:?}: the other version was watched elsewhere"
        );
        assert!(!told, "{old:?}");
    }
    // Subtitles say nothing of that: the title had one video file all the time.
    for (before, old, after) in [
        (ALONE, None, RUSSIAN),
        (ALONE, Some(OLD_ALONE), RUSSIAN),
        (RUSSIAN, None, ALONE),
        (ALONE, None, ALONE),
    ] {
        let (place, told) = after_another_device(before, old, after, true);
        assert_eq!(place, 1800.0, "{old:?}: this file was watched elsewhere");
        assert!(told, "{old:?}");
    }
}

#[test]
fn each_of_two_files_keeps_its_own_place() {
    let dir = tempfile::tempdir().unwrap();
    let turned: &[File] = &[TWO[1], TWO[0]];
    let with_subtitles: &[File] = &[
        ("other", Some("two"), &["rus"]),
        ("edit", Some("one"), &["heb"]),
    ];
    let probe = || (206, vec![0], PROBE);
    let mut answers = vec![(200, account(1), ""), rows(TWO)];
    for files_now in [TWO, TWO, turned, turned, with_subtitles, with_subtitles] {
        answers.extend([files(files_now), probe()]);
    }
    let (url, _calls) = serve_with_headers(answers);
    let mut client = Jellyfin::default();
    login(&mut client, &url);
    request(&mut client, scope(&dir, false));
    request(&mut client, json!({"action":"recent","browse":true}));
    let mut open = |version: &str| {
        let play = json!({"action":"play","id":ID,"version":version});
        request(&mut client, play)
    };
    let first = open("edit");
    assert_eq!(first["resumeAt"], 0.0);
    let mut watch = |stream: &Value, at: f64| {
        request(&mut client, observe(stream, at - 10.0, false));
        request(&mut client, observe(stream, at, true));
    };
    watch(&first["stream"], 410.0);
    let play = json!({"action":"play","id":ID,"version":"other"});
    let second = request(&mut client, play);
    assert_eq!(second["resumeAt"], 0.0);
    request(&mut client, observe(&second["stream"], 890.0, false));
    request(&mut client, observe(&second["stream"], 900.0, true));
    for _ in ["the other way round", "with subtitles beside both"] {
        for (version, place) in [("edit", 410.0), ("other", 900.0)] {
            let play = json!({"action":"play","id":ID,"version":version});
            assert_eq!(request(&mut client, play)["resumeAt"], place, "{version}");
        }
    }
    assert_eq!(places(&dir).len(), 2);
}

/// Back to an older version, which sees the film to its end under a name of its own. Then the
/// subtitles that are part of that name go.
#[test]
fn a_film_that_an_older_version_saw_to_its_end_begins_anew() {
    let film = watched_then(RUSSIAN, ALONE, false, |book| {
        let mut end = book["marks"][0].clone();
        end["revision"] = OLD_RUSSIAN.into();
        end["when"] = (end["when"].as_u64().unwrap() + 1).into();
        end["position"] = 0.0.into();
        end["finished"] = true.into();
        book["marks"].as_array_mut().unwrap().insert(0, end);
    });
    assert_eq!(film.again["resumeAt"], 0.0);
}

/// The last word on the title is that another file was seen to its end, and that file went.
#[test]
fn the_end_of_another_file_leaves_the_place_in_this_one() {
    let other = "files:Ubg0okSISgziPvOiWYsheC2rjr/6xGeNJLsuJakyDI0=";
    // Also when the version before this one wrote all of it.
    for (old, end) in [(None, other), (Some(OLD_ALONE), OLD_HEBREW)] {
        let film = watched_then(ALONE, ALONE, false, |book| {
            let marks = book["marks"].as_array_mut().unwrap();
            if let Some(old) = old {
                marks[0]["revision"] = old.into();
            }
            let mut last = marks[0].clone();
            last["revision"] = end.into();
            last["when"] = (last["when"].as_u64().unwrap() + 1).into();
            last["position"] = 0.0.into();
            last["finished"] = true.into();
            marks.insert(0, last);
        });
        assert_eq!(film.again["resumeAt"], 410.0, "{end}");
    }
}
