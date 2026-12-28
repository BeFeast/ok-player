use super::*;
use std::io::Write;

const SRT: &str = "1\n00:00:01,010 --> 00:00:02,123\nHello!\n\n";

fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
    for &(name, contents) in files {
        zip.start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(contents).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn row() -> Value {
    json!({
        "IDMovieImdb":"17136","MovieName":"Metropolis","MovieYear":"1927","MovieKind":"movie",
        "SubFileName":"Metropolis.1927.srt","SubFormat":"srt","MovieFPS":"24.000",
        "SubLanguageID":"eng","SubEncoding":"UTF-8","SubSumCD":"1","SubHearingImpaired":"1",
        "ZipDownloadLink":"https://dl.opensubtitles.org/en/download/src-api/vrf-1234abba/subad/123",
    })
}

#[test]
fn query_uses_only_a_verified_imdb_id_or_the_explicit_title() {
    let (url, id) = query("Private Title", "eng", Some("tt0017136")).unwrap();
    assert_eq!(id.as_deref(), Some("tt0017136"));
    assert_eq!(
        url,
        "https://rest.opensubtitles.org/search/imdbid-0017136/sublanguageid-eng"
    );
    assert_eq!(url, query("tt0017136", "eng", None).unwrap().0);
    assert_eq!(
        query("A & B", "all", None).unwrap().0,
        "https://rest.opensubtitles.org/search/query-a+%26+b"
    );
    for title in [
        "",
        "/media/movie",
        "a\\b",
        "a\r\nb",
        "okp-jellyfin://private",
    ] {
        assert!(search(title, "rus", None, None).is_err());
    }
    assert!(search("Example", "eng/invalid", None, None).is_err());
    assert!(search("Example", "eng", Some("tt1?x=y"), None).is_err());
}

#[test]
fn ambiguous_titles_do_not_send_an_arbitrary_match_to_wyzie() {
    let mut remake = row();
    remake["IDMovieImdb"] = "293416".into();
    remake["MovieYear"] = "2001".into();
    let choices = [row(), remake];
    assert_eq!(resolve(&choices, "Metropolis"), None);
    assert_eq!(
        resolve(&choices, "Metropolis (1927)").as_deref(),
        Some("tt0017136")
    );
    assert_eq!(
        resolve(&choices, "Metropolis 2001").as_deref(),
        Some("tt0293416")
    );
    assert_eq!(resolve(&choices, "Unknown"), None);
}

#[test]
fn search_filters_wrong_cuts_languages_duplicate_or_untrusted_archives() {
    let valid = row();
    let inputs = [valid.clone(), valid];
    assert!(open_rows(&inputs, "rus", None).is_empty());
    assert!(open_rows(&inputs, "eng", Some("tt0293416")).is_empty());
    let reply = list(open_rows(&inputs, "eng", Some("tt0017136")), None).unwrap();
    let results = reply["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["language"], "eng");
    assert!(field(&results[0], "title").ends_with("24 fps · SDH"));
    assert!(!reply.to_string().contains("1234abba"));
    assert!(Uuid::parse_str(field(&results[0], "id")).is_ok());
    assert_eq!(fetch("https://example.invalid/anything"), Err(EXPIRED));
    let mut invalid = row();
    for suffix in ["/../../", "?redirect=elsewhere", "@example.invalid", ".zip"] {
        invalid["ZipDownloadLink"] = format!("{}{suffix}", field(&row(), "ZipDownloadLink")).into();
        assert!(open_rows(std::slice::from_ref(&invalid), "all", None).is_empty());
    }
}

#[test]
fn wyzie_links_are_not_returned_to_the_ui_and_cannot_leave_the_provider() {
    let mut file = json!({"url":"https://sub.wyzie.io/c/example/id/12?tok=private", "source":"alpha",
        "language":"he","release":"Example","isHearingImpaired":true});
    let reply = list(wyzie_rows(std::slice::from_ref(&file), "heb"), None).unwrap();
    assert_eq!(reply["results"][0]["provider"], "Wyzie · alpha");
    assert_eq!(reply["results"][0]["language"], "heb");
    assert_eq!(reply["results"][0]["title"], "Example · SDH");
    assert!(!reply.to_string().contains("private"));
    assert!(wyzie_rows(std::slice::from_ref(&file), "eng").is_empty());
    file["ai"] = true.into();
    assert!(wyzie_rows(std::slice::from_ref(&file), "all").is_empty());
    file["ai"] = false.into();
    file["url"] = "https://sub.wyzie.io@example.invalid/c/example/id/12?tok=private".into();
    assert!(wyzie_rows(&[file], "heb").is_empty());
}

#[test]
fn only_a_single_readable_srt_is_unpacked_entirely_in_memory() {
    let bytes = archive(&[("readme.nfo", b"ignored"), ("nested/f.SRT", SRT.as_bytes())]);
    assert_eq!(unpack(bytes, "ASCII").unwrap(), SRT);
    assert!(unpack(vec![0; 64], "UTF-8").is_err());
    assert!(unpack(archive(&[("f.exe", b"bad")]), "UTF-8").is_err());
    assert!(unpack(archive(&[("a.srt", b"a"), ("b.srt", b"b")]), "UTF-8").is_err());
    assert!(unpack(archive(&[("f.srt", &vec![0; LIMIT + 1])]), "UTF-8").is_err());
}

#[test]
fn old_russian_and_hebrew_encodings_decode_before_parsing() {
    for (language, text, codec) in [
        ("CP1251", "Привет", encoding_rs::WINDOWS_1251),
        ("CP1255", "שלום", encoding_rs::WINDOWS_1255),
    ] {
        let expected = SRT.replace("Hello!", text);
        let (bytes, _, _) = codec.encode(&expected);
        let raw = unpack(archive(&[("movie.srt", &bytes)]), language).unwrap();
        assert_eq!(sanitize(&raw).unwrap(), expected);
    }
}

#[test]
fn plain_cues_keep_timing_and_reject_markup_only_or_invalid_responses() {
    let raw = SRT.replace("Hello!", "{\\an8}<i>Hello!</i>");
    assert_eq!(sanitize(&raw).unwrap(), SRT);
    assert_eq!(sanitize("<html>Error</html>"), Err(BAD_FILE));
    assert_eq!(sanitize(&SRT.replace("02,123", "01,000")), Err(BAD_FILE));
    assert_eq!(sanitize(&SRT.replace("Hello!", "x\0y")), Err(BAD_FILE));
}

#[test]
fn a_damaged_cue_costs_itself_and_the_lines_stay_apart() {
    let raw = "1\n00:00:01,000 --> 00:00:02,000\n<i>- Ты где?</i>\n- Дома.\n\n\
        2\n00:00:02,500 --> 00:00:02,300\nНазад\n\n\
        3\n00:00:03,000 --> 00:00:03,500\n<b></b>\n\n\
        4\n00:00:05,000 --> 00:00:06,000\n- מי שם?\n- אני {x} --> {\\an8}.\n";
    assert_eq!(
        sanitize(raw).unwrap(),
        "1\n00:00:01,000 --> 00:00:02,000\n- Ты где?\n- Дома.\n\n\
         2\n00:00:05,000 --> 00:00:06,000\n- מי שם?\n- אני --› .\n\n"
    );
    let long = format!(
        "{raw}\n5\n00:00:07,000 --> 00:00:08,000\n{}\n",
        "x".repeat(40_000)
    );
    assert_eq!(sanitize(&long), sanitize(raw));
}

#[test]
#[ignore = "explicit live public domain movie search and download"]
fn live_metropolis_search_and_preview() {
    let reply = search("Metropolis 1927", "eng", None, None).unwrap();
    let hits = reply["results"].as_array().unwrap();
    let selected = hits
        .iter()
        .find(|hit| field(hit, "title").starts_with("Metropolis 1927"))
        .unwrap();
    let text = fetch(field(selected, "id")).unwrap();
    let count = srt::parse(Some(&text)).len();
    assert!(count > 30);
    println!(
        "OpenSubtitles verified: {} English results, {count} cues",
        hits.len()
    );
}
