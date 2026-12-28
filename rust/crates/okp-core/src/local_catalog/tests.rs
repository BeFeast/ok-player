use super::*;

fn send(catalog: &LocalCatalog, request: Value) -> Value {
    catalog.request(&serde_json::to_vec(&request).unwrap())
}

#[test]
fn filenames_distinguish_episodes_and_features_from_trailers_and_capture_dates() {
    for (name, expected) in [
        ("Feature.Name.2024.1080p.mkv", VideoKind::Movie),
        ("Movie 2001 (1968) [4K]", VideoKind::Movie),
        ("Episode.Name.S03E05.1080p.mkv", VideoKind::Episode),
        ("Мой сериал 1x03", VideoKind::Episode),
        ("Feature.Name.2024.Trailer.mp4", VideoKind::File),
        ("Screen Recording 2024-01-01.mov", VideoKind::File),
        ("Запись экрана 2024.mov", VideoKind::File),
        ("IMG_2024.MOV", VideoKind::File),
        ("Wedding.mkv", VideoKind::File),
    ] {
        assert_eq!(classify_title(name), expected, "{name}");
    }
    assert_eq!(identify("Movie 2001 (1968) [4K]").title, "Movie 2001");
    assert_eq!(
        series_name("Episode.Name.S03E05.1080p.mkv").as_deref(),
        Some("Episode Name")
    );
    assert_eq!(series_name("Film (2024)"), None);
}

#[test]
fn edition_suggestions_require_a_matching_film_title_and_year() {
    let temp = tempfile::tempdir().unwrap();
    let hint = |name: &str| item(&temp.path().join(name), false).unwrap().film_hint;
    let film = hint("Beacon.Cove.2024.1080p.mov");
    assert!(film.is_some());
    assert_eq!(film, hint("Beacon Cove (2024) Extended.mkv"));
    assert_eq!(film, film_hint("  Beacon   COVE ", Some(2024)));
    assert_ne!(film, hint("Beacon.Cove.1997.mkv"));
    assert_ne!(film, hint("Beacon.Cove.II.2024.mkv"));
    assert_eq!(hint("Beacon.Cove.2024.S01E03.mkv"), None);
    assert_eq!(hint("Beacon.Cove.2024.Trailer.mov"), None);
    assert_eq!(film_hint("Beacon Cove", None), None);
}

#[test]
fn scan_is_profile_scoped_in_memory_and_reversible_without_touching_media_or_history() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("downloads");
    let sub = root.join("videos");
    fs::create_dir_all(&sub).unwrap();
    for name in [
        "Episode.S01E10.mkv",
        "Episode.S01E2.mp4",
        "IMG_2024.MOV",
        "Feature.2021.1080p.MKV",
        "Feature.2021.1080p.srt",
        "Album.flac",
        "._hidden.mp4",
    ] {
        fs::write(sub.join(name), []).unwrap();
    }
    fs::write(
        sub.join("Feature.2021.1080p.nfo"),
        "<movie><title>Local name</title></movie>",
    )
    .unwrap();
    let config = temp.path().join("profile");
    let catalog = LocalCatalog::new(&config).unwrap();
    let add = json!({"action":"add","path":root,"online":false});
    assert_eq!(send(&catalog, add.clone())["error"], PRIVATE);
    assert!(!config.exists());
    catalog.set_private(false);
    let rows = send(&catalog, add.clone());
    assert_eq!(rows["items"].as_array().unwrap().len(), 4);
    assert_eq!(rows["items"][0]["filename"], "Episode.S01E2.mp4");
    assert_eq!(rows["items"][3]["title"], "Local name");
    assert_eq!(rows["items"][3]["year"], 2021);
    assert!(rows["items"][3]["lookupTitle"].is_null());
    let check = json!({"action":"check","path":rows["items"][3]["path"]});
    assert_eq!(send(&catalog, check.clone())["available"], true);
    assert_eq!(
        send(
            &catalog,
            json!({"action":"details","path":rows["items"][3]["path"]})
        )["error"],
        NO_ACCESS
    );
    assert!(send(&catalog, add)["error"].is_string());
    let config_contents = fs::read_to_string(config.join(SETTINGS)).unwrap();
    assert!(!config_contents.contains("Feature"));
    let scan = json!({"action":"scan"});
    let other = LocalCatalog::new(&temp.path().join("other")).unwrap();
    assert_eq!(send(&other, scan.clone())["items"], json!([]));
    let restored = LocalCatalog::new(&config).unwrap();
    assert_eq!(send(&restored, scan.clone()), rows);
    let path = &rows["folders"][0]["path"];
    let permission = json!({"action":"permission", "path":path, "online":true});
    assert_eq!(send(&restored, permission.clone())["error"], PRIVATE);
    restored.set_private(false);
    let permitted = send(&restored, permission);
    assert_eq!(permitted["items"][3]["lookupTitle"], "Feature");
    assert!(permitted["items"][2]["lookupTitle"].is_null());
    assert_eq!(
        send(&restored, json!({"action":"remove","path":path}))["items"],
        json!([])
    );
    assert_eq!(send(&restored, check)["error"], NO_ACCESS);
    assert!(sub.join("Feature.2021.1080p.MKV").exists());
    assert_eq!(fs::read_dir(config).unwrap().count(), 1);
}

#[test]
fn catalog_skips_application_resources_but_keeps_transport_streams() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("downloads");
    let resources = root.join("Tool.bundle/Contents/Resources");
    fs::create_dir_all(&resources).unwrap();
    let script = resources.join("helper.ts");
    fs::write(&script, b"export const value = 42;").unwrap();
    let app = root.join("Tool.APP");
    fs::create_dir(&app).unwrap();
    fs::write(app.join("intro.mov"), []).unwrap();
    let videos = root.join("my.bundle.backup");
    fs::create_dir(&videos).unwrap();
    let stream = videos.join("recording.ts");
    fs::write(&stream, []).unwrap();

    let config = temp.path().join("config");
    let catalog = LocalCatalog::new(&config).unwrap();
    catalog.set_private(false);
    let add = |path: &Path| json!({"action":"add","path":path,"online":false});
    let snapshot = send(&catalog, add(&root));
    assert_eq!(snapshot["partial"], false);
    assert_eq!(snapshot["items"].as_array().unwrap().len(), 1);
    assert_eq!(snapshot["items"][0]["path"], json!(stream));
    let reopened = LocalCatalog::new(&config).unwrap();
    assert_eq!(send(&reopened, json!({"action":"scan"})), snapshot);
    let check = |path: &Path| send(&reopened, json!({"action":"check","path":path}));
    assert_eq!(check(&script)["error"], NO_ACCESS);
    assert_eq!(check(&stream)["available"], true);
    let other = LocalCatalog::new(&temp.path().join("other")).unwrap();
    other.set_private(false);
    assert_eq!(send(&other, add(&resources))["error"], NO_ACCESS);
    assert_eq!(fs::read(script).unwrap(), b"export const value = 42;");
}

#[cfg(unix)]
#[test]
fn hidden_folders_symlinks_replaced_roots_and_corrupt_settings_fail_closed() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("approved");
    fs::create_dir_all(folder.join(".hidden")).unwrap();
    fs::write(folder.join(".hidden/video.mov"), []).unwrap();
    fs::write(temp.path().join("outside.mov"), []).unwrap();
    symlink(temp.path(), folder.join("cycle")).unwrap();
    symlink(temp.path().join("outside.mov"), folder.join("link.mov")).unwrap();
    let config = temp.path().join("config");
    let catalog = LocalCatalog::new(&config).unwrap();
    catalog.set_private(false);
    let add = json!({"action":"add","path":folder,"online":true});
    assert_eq!(send(&catalog, add.clone())["items"], json!([]));
    fs::rename(&folder, temp.path().join("relocated")).unwrap();
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("different.mov"), []).unwrap();
    let result = send(&catalog, json!({"action":"scan"}));
    assert_eq!(result["folders"][0]["available"], false);
    assert_eq!(result["items"], json!([]));
    fs::write(config.join(SETTINGS), b"broken").unwrap();
    assert_eq!(send(&catalog, add)["error"], READ_FAILURE);
    assert_eq!(fs::read(config.join(SETTINGS)).unwrap(), b"broken");
}

#[test]
fn sidecars_classify_unlabelled_files_without_offering_private_titles_to_a_provider() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("videos");
    fs::create_dir(&root).unwrap();
    for name in ["001", "002", "003"] {
        fs::write(root.join(format!("{name}.mov")), []).unwrap();
    }
    let xml = "<movie><title>Private title</title><year>1984</year></movie>";
    let mut wide = vec![0xff, 0xfe];
    wide.extend(xml.encode_utf16().flat_map(u16::to_le_bytes));
    fs::write(root.join("001.nfo"), wide).unwrap();
    fs::write(
        root.join("002.nfo"),
        "<episodedetails><title>Chapter</title><aired>2014-04-03</aired></episodedetails>",
    )
    .unwrap();
    fs::write(root.join("movie.nfo"), xml).unwrap();
    let catalog = LocalCatalog::new(&temp.path().join("config")).unwrap();
    catalog.set_private(false);
    let rows = send(&catalog, json!({"action":"add","path":root,"online":true}));
    let items = rows["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    let named = |file: &str| items.iter().find(|row| row["filename"] == file).unwrap();
    assert_eq!(named("001.mov")["kind"], "movie");
    assert_eq!(named("001.mov")["year"], 1984);
    assert_eq!(named("001.mov")["title"], "Private title");
    assert_eq!(named("002.mov")["kind"], "episode");
    assert_eq!(named("002.mov")["year"], 2014);
    assert_eq!(named("003.mov")["kind"], "file");
    assert!(items.iter().all(|row| row["lookupTitle"].is_null()));
}

#[test]
fn a_partial_scan_identifies_just_the_affected_folder() {
    let root = tempfile::tempdir().unwrap();
    let deep = root.path().join("deep");
    let other = root.path().join("ordinary");
    fs::create_dir_all(deep.join("x/".repeat(65))).unwrap();
    fs::create_dir(&other).unwrap();
    let folders = [&deep, &other].map(|path| Folder::create(path, false).unwrap());
    let rows = Scan::snapshot(&folders, &Probe::default(), &mut HashMap::new());
    assert_eq!(rows["partial"], true);
    assert_eq!(rows["folders"][0]["partial"], true);
    assert_eq!(rows["folders"][1]["partial"], false);
}

#[cfg(unix)]
#[test]
fn links_are_reported_but_never_listed_until_their_target_is_added() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (root, nas) = (base.join("Downloads"), base.join("nas"));
    fs::create_dir_all(root.join("inside")).unwrap();
    fs::create_dir_all(nas.join("Season 10")).unwrap();
    fs::create_dir_all(nas.join("Season 9")).unwrap();
    fs::write(nas.join("Film.2020.mkv"), []).unwrap();
    symlink(&nas, root.join("Server")).unwrap();
    symlink("inside", root.join("Local shortcut")).unwrap();
    symlink("/nowhere/at/all", root.join("Away")).unwrap();
    let catalog = LocalCatalog::new(&base.join("config")).unwrap();
    catalog.set_private(false);
    let add = |path: &Path| json!({"action":"add","path":path,"online":false});
    let rows = send(&catalog, add(&root));
    assert_eq!(rows["items"], json!([]));
    assert_eq!(rows["partial"], false);
    let names: Vec<_> = rows["links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| &l["name"])
        .collect();
    assert_eq!(names, ["Away", "Server"]);
    assert_eq!(rows["links"][1]["target"], json!(nas));

    let level = send(
        &catalog,
        json!({"action":"browse","path":root.join("Server")}),
    );
    assert_eq!(level["target"], json!(nas));
    assert_eq!(level["subfolders"][0]["name"], "Season 9");
    assert_eq!(level["items"][0]["path"], json!(nas.join("Film.2020.mkv")));
    assert!(
        send(
            &catalog,
            json!({"action":"browse","path":"/nowhere/at/all"})
        )["error"]
            .is_string()
    );
    assert_eq!(send(&catalog, json!({"action":"scan"}))["items"], json!([]));

    assert_eq!(
        send(&catalog, add(&nas))["items"][0]["filename"],
        "Film.2020.mkv"
    );
    fs::rename(&nas, base.join("unplugged")).unwrap();
    let away = send(&catalog, json!({"action":"scan"}));
    assert_eq!(away["items"][0]["available"], false);
    fs::rename(base.join("unplugged"), &nas).unwrap();
    assert_eq!(
        send(&catalog, json!({"action":"scan"}))["items"][0]["available"],
        true
    );
}

#[cfg(unix)]
#[test]
fn a_folder_keeps_its_grant_when_the_system_renumbers_its_volume() {
    let temp = tempfile::tempdir().unwrap();
    let mut folder = Folder::create(temp.path(), false).unwrap();
    folder.device ^= 1;
    assert!(folder.available());
    folder.inode ^= 1;
    assert!(!folder.available());
}

fn impatient() -> Probe {
    Probe {
        patience: Duration::from_millis(100),
        ..Probe::default()
    }
}

#[test]
fn a_silent_server_costs_one_wait_and_never_a_second_thread() {
    let probe = impatient();
    let server = Path::new("/server");
    let (release, held) = mpsc::channel::<()>();
    let silent = probe.answer(server, move || held.recv().is_ok());
    assert_eq!(silent, Answer::Silent);
    let (ask, asked) = mpsc::channel();
    let again = probe.answer(server, move || ask.send(()).is_ok());
    assert_eq!(again, Answer::Silent);
    // The unused question is dropped at once. A second thread would send.
    assert!(asked.recv().is_err(), "a second thread asked");
    // The same questions, with time for a busy machine to start the thread that answers.
    let patient = Probe {
        patience: Duration::from_secs(30),
        ..probe
    };
    assert_eq!(patient.answer(Path::new("/local"), || true), Answer::Yes);
    drop(release);
}

#[test]
fn a_disk_that_wakes_up_late_is_reported_and_its_answer_is_kept() {
    let probe = impatient();
    let disk = Path::new("/disk");
    let (wake, asleep) = mpsc::channel::<()>();
    let early = probe.answer(disk, move || asleep.recv().is_ok());
    assert_eq!(early, Answer::Silent);
    let (tell, told) = mpsc::channel();
    let waiting = probe.clone();
    std::thread::spawn(move || {
        waiting.settle(Path::new("/disk"));
        tell.send(())
    });
    assert!(told.recv_timeout(Duration::from_millis(100)).is_err());
    wake.send(()).unwrap();
    told.recv_timeout(Duration::from_secs(5)).unwrap();
    // The next scan uses the answer that came late and does not wait again.
    assert_eq!(probe.answer(disk, || false), Answer::Yes);
}

#[cfg(unix)]
#[test]
fn a_link_to_a_silent_server_does_not_hold_the_folder_around_it() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let (root, other) = (base.join("Films"), base.join("Other"));
    fs::create_dir_all(root.join("Local")).unwrap();
    fs::create_dir(&other).unwrap();
    fs::write(root.join("Film.2020.mkv"), []).unwrap();
    for (name, target) in [
        ("Again", root.join("Local")),
        ("Other", other.clone()),
        ("Silent", other.clone()),
        ("Silent.2021.mkv", other.clone()),
        ("Gone", base.join("nothing")),
    ] {
        symlink(target, root.join(name)).unwrap();
    }
    let (release, held) = mpsc::channel::<()>();
    let held = Mutex::new(held);
    let follow = links::Follow::new(Duration::from_secs(5), move |link| {
        let name = link.file_name().unwrap().to_str().unwrap();
        if name.starts_with("Silent") {
            let _ = held.lock().unwrap().recv();
            return links::Target::Unknown;
        }
        match link.canonicalize() {
            Ok(path) => links::Target::Folder(path),
            Err(_) => links::Target::Other,
        }
    });
    let (tell, told) = mpsc::channel();
    let folder = root.clone();
    std::thread::spawn(move || tell.send(links::browse(&folder, &follow)));
    // The silent links take the whole five seconds, in which the others answer on any machine.
    let level = told
        .recv_timeout(Duration::from_secs(60))
        .expect("the folder must be listed without the silent server");
    let paths = |key: &str| -> Vec<PathBuf> {
        serde_json::from_value(
            level[key]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row["path"].clone())
                .collect(),
        )
        .unwrap()
    };
    assert_eq!(
        paths("subfolders"),
        [root.join("Local"), other, root.join("Silent")]
    );
    assert_eq!(
        paths("items"),
        [root.join("Film.2020.mkv"), root.join("Silent.2021.mkv")]
    );
    assert_eq!(level["partial"], false);
    drop(release);
}

#[cfg(unix)]
#[test]
fn an_interrupted_scan_keeps_the_videos_it_could_not_reach() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("videos");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("clip.mov"), []).unwrap();
    let mode = |bits| fs::set_permissions(&root, fs::Permissions::from_mode(bits)).unwrap();
    let folders = [Folder::create(&root, false).unwrap()];
    let mut seen = HashMap::new();
    let mut scan = || Scan::snapshot(&folders, &Probe::default(), &mut seen);
    assert_eq!(scan()["items"][0]["available"], true);
    mode(0o000);
    if fs::read_dir(&root).is_ok() {
        return; // Root ignores permissions.
    }
    let refused = links::browse(&root, &links::Follow::default());
    let (first, second) = (scan(), scan());
    mode(0o700);
    assert_eq!(refused["reason"], "denied");
    for interrupted in [first, second] {
        assert_eq!(interrupted["partial"], true);
        assert_eq!(interrupted["items"][0]["filename"], "clip.mov");
        assert_eq!(interrupted["items"][0]["available"], false);
    }
    fs::remove_file(root.join("clip.mov")).unwrap();
    assert_eq!(scan()["items"], json!([]), "a complete scan is the truth");
}

#[cfg(unix)]
#[test]
fn a_subfolder_of_another_user_is_counted_without_a_warning() {
    use std::os::unix::fs::PermissionsExt;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("videos");
    let closed = root.join("backup");
    fs::create_dir_all(&closed).unwrap();
    fs::write(root.join("clip.mov"), []).unwrap();
    let mode = |path: &Path, bits| {
        fs::set_permissions(path, fs::Permissions::from_mode(bits)).unwrap();
    };
    let scan = |folders: &[Folder]| Scan::snapshot(folders, &Probe::default(), &mut HashMap::new());
    mode(&closed, 0o000);
    // Permissions do not stop root, so such a run cannot show the difference.
    if fs::read_dir(&closed).is_ok() {
        return;
    }
    let folders = [Folder::create(&root, false).unwrap()];
    let rows = scan(&folders);
    assert_eq!(rows["partial"], false);
    assert_eq!(rows["folders"][0]["skipped"], 1);
    assert_eq!(rows["items"].as_array().unwrap().len(), 1);
    mode(&closed, 0o700);
    mode(&root, 0o000);
    let refused = scan(&folders);
    mode(&root, 0o700);
    assert_eq!(
        refused["partial"], true,
        "the chosen folder itself still warns"
    );
}

#[test]
fn a_shell_that_reads_folders_itself_gets_the_choice_without_a_scan() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap().join("Films");
    // Windows answers with a prefix that the list does not keep.
    let root = PathBuf::from(root.to_str().unwrap().trim_start_matches(r"\\?\"));
    fs::create_dir_all(root.join("2024")).unwrap();
    fs::write(root.join("a.mkv"), []).unwrap();
    let config = temp.path().join("config");
    let catalog = LocalCatalog::new(&config).unwrap();
    let choose = |path: &Path| send(&catalog, json!({"action":"choose","path":path}));
    let folders = || send(&catalog, json!({"action":"folders"}));
    assert_eq!(folders(), json!({"folders":[]}));
    assert_eq!(choose(&root)["error"], PRIVATE);
    assert!(!config.exists());

    catalog.set_private(false);
    let kept = choose(&root);
    assert_eq!(kept, json!({"folders":[{"path":root,"online":false}]}));
    for inside_or_same in [&root, &root.join("2024")] {
        let refused = choose(inside_or_same)["error"].to_string();
        assert!(refused.contains("overlap"), "{refused}");
    }
    assert!(choose(Path::new("Films"))["error"].is_string());

    // Away or not, the choice stays and can be taken back.
    fs::rename(&root, temp.path().join("away")).unwrap();
    assert_eq!(folders(), kept);
    let forget = json!({"action":"forget","path":root});
    catalog.set_private(true);
    assert_eq!(send(&catalog, forget.clone())["error"], PRIVATE);
    assert_eq!(folders(), kept);
    catalog.set_private(false);
    assert_eq!(send(&catalog, forget), json!({"folders":[]}));
    assert!(temp.path().join("away/a.mkv").exists());

    fs::write(config.join(SETTINGS), b"broken").unwrap();
    assert_eq!(folders()["error"], READ_FAILURE);
    assert_eq!(choose(temp.path())["error"], READ_FAILURE);
    assert_eq!(fs::read(config.join(SETTINGS)).unwrap(), b"broken");
}

#[cfg(windows)]
#[test]
fn a_whole_drive_or_share_is_kept_without_asking_it() {
    let temp = tempfile::tempdir().unwrap();
    let catalog = LocalCatalog::new(temp.path()).unwrap();
    catalog.set_private(false);
    let choose = |path: &str| send(&catalog, json!({"action":"choose","path":path}));
    choose(r"q:\");
    choose(r"\\server.invalid\share\");
    assert!(choose(r"Q:\Films")["error"].is_string());
    let kept = send(&catalog, json!({"action":"folders"}));
    assert_eq!(kept["folders"][0]["path"], r"Q:\");
    assert_eq!(kept["folders"][1]["path"], r"\\server.invalid\share");
}
