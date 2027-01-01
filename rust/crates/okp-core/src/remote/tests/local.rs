//! The library and the places of a device that plays for itself (#1778).
use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::Path;

mod episodes;
mod home;
mod shares;

const FILM: u128 = 11;
const OTHER_FILM: u128 = 12;
const EPISODE: u128 = 31;

/// A server that answers by path, because giving a stream back asks it on a thread of its own.
struct Server {
    address: String,
    image_delay: Arc<AtomicU64>,
    image_peak: Arc<AtomicU64>,
    asked: Arc<Mutex<Vec<String>>>,
    libraries: Arc<Mutex<Vec<Value>>>,
    titles: Arc<Mutex<Vec<Value>>>,
    /// The files of every title.
    files: Arc<Mutex<Vec<Value>>>,
    /// The libraries it lists to nobody.
    refused: Arc<Mutex<Vec<String>>>,
    /// The questions it is too busy for.
    busy: Arc<Mutex<Vec<String>>>,
    /// The questions whose answers are lost on the way.
    silent: Arc<Mutex<Vec<String>>>,
    /// What its clock says, when that is not the time.
    date: Arc<Mutex<Option<String>>>,
}

fn begun(mut title: Value, seconds: u64, date: &str) -> Value {
    title["UserData"] =
        json!({"PlaybackPositionTicks":seconds * 10_000_000,"LastPlayedDate":date,"Played":false});
    title
}

fn file(id: &str) -> Value {
    json!({"Id":id,"Protocol":"File","SupportsTranscoding":true,"Container":"mkv",
        // The length the core gives a stream, so only its own word keeps the place from a server.
        "RunTimeTicks":60_000_000_000_u64,"Size":0,"MediaStreams":[
            {"Type":"Video","Index":0,"Codec":"h264","Profile":"High","Level":41,"Width":1920,
                "Height":1080,"VideoRangeType":"SDR"},
            {"Type":"Audio","Index":1,"Codec":"aac","Channels":2,"Title":id},
            {"Type":"Audio","Index":2,"Codec":"ac3","Channels":6},
            {"Type":"Subtitle","Index":3,"Codec":"subrip"}]})
}

impl Server {
    fn start(libraries: Vec<Value>, titles: Vec<Value>) -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = Self {
            address: format!("http://{}", listener.local_addr().unwrap()),
            image_delay: Arc::default(),
            image_peak: Arc::default(),
            asked: Arc::default(),
            libraries: Arc::new(Mutex::new(libraries)),
            titles: Arc::new(Mutex::new(titles)),
            files: Arc::new(Mutex::new(vec![file("file")])),
            refused: Arc::default(),
            busy: Arc::default(),
            silent: Arc::default(),
            date: Arc::default(),
        };
        let image_delay = server.image_delay.clone();
        let image_peak = server.image_peak.clone();
        let active = Arc::new(AtomicU64::new(0));
        let asked = Arc::clone(&server.asked);
        let libraries = Arc::clone(&server.libraries);
        let titles = Arc::clone(&server.titles);
        let files = Arc::clone(&server.files);
        let refused = Arc::clone(&server.refused);
        let busy = Arc::clone(&server.busy);
        let silent = Arc::clone(&server.silent);
        let date = Arc::clone(&server.date);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:")
                    {
                        length = value.trim().parse().unwrap();
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let mut sent = vec![0; length];
                reader.read_exact(&mut sent).unwrap();
                asked.lock().unwrap().push(line.trim().to_owned());
                if line.contains("/Images/") && image_delay.load(Ordering::Relaxed) == u64::MAX {
                    let _ = write!(
                        stream,
                        "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    );
                    continue;
                }
                if line.contains("/Images/") && image_delay.load(Ordering::Relaxed) > 0 {
                    let wait = image_delay.load(Ordering::Relaxed);
                    let active = active.clone();
                    image_peak
                        .fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(wait));
                        active.fetch_sub(1, Ordering::SeqCst);
                        let mut jpg = vec![];
                        image::codecs::jpeg::JpegEncoder::new(&mut jpg)
                            .encode_image(&image::RgbImage::new(64, 64))
                            .unwrap();
                        let _ = write!(
                            stream,
                            "HTTP/1.1 200 OK\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            jpg.len()
                        );
                        let _ = stream.write_all(&jpg);
                    });
                    continue;
                }
                let reply = if line.contains("/PlaybackInfo") {
                    json!({"MediaSources":*files.lock().unwrap()})
                } else {
                    Self::reply(&line, &libraries.lock().unwrap(), &titles.lock().unwrap())
                };
                let among = |list: &Mutex<Vec<String>>| {
                    let list = list.lock().unwrap();
                    list.iter().any(|id| line.contains(id.as_str()))
                };
                let reply = if line.starts_with("POST ") && !among(&refused) && !among(&busy) {
                    shares::write(&line, &sent, &mut titles.lock().unwrap()).unwrap_or(reply)
                } else {
                    reply
                };
                if among(&silent) {
                    continue; // it has done what it was asked, and the answer is lost
                }
                let (status, body) = if among(&refused) {
                    ("401 Unauthorized", not_permitted())
                } else if among(&busy) {
                    ("503 Service Unavailable", String::new())
                } else {
                    ("200 OK", reply.to_string())
                };
                let date = date.lock().unwrap().clone();
                let date = date.map(|it| format!("Date: {it}\r\n")).unwrap_or_default();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{date}Content-Length: {}\r\n\
                     Connection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        server
    }

    fn reply(line: &str, libraries: &[Value], titles: &[Value]) -> Value {
        let list = |rows: Vec<Value>| json!({"Items":rows,"TotalRecordCount":rows.len()});
        let within = |title: &&Value| match line.split("parentId=").nth(1) {
            // `In`: a collection that has it besides the library where it lies.
            Some(parent) => [&title["ParentId"], &title["In"]].contains(&&json!(parent[..32])),
            None => true,
        };
        if line.contains("/Users/AuthenticateByName") {
            return json!({"User":{"Name":"Viewer","Id":Uuid::from_u128(21)},
                "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"});
        }
        if line.contains("/Users/Me") {
            return json!({"Name":"Viewer","Id":Uuid::from_u128(21)});
        }
        if line.contains("/UserViews") {
            return list(libraries.to_vec());
        }
        if let Some(item) = line.split("/UserItems/").nth(1)
            && line.contains("/UserData")
        {
            let mut data = json!({"ItemId":&item[..32],"PlaybackPositionTicks":0,"Played":false,
                "PlayCount":0,"LastPlayedDate":null});
            let title = titles.iter().find(|title| title["Id"] == item[..32]);
            for (key, value) in title
                .iter()
                .filter_map(|it| it["UserData"].as_object())
                .flatten()
            {
                data[key] = value.clone();
            }
            return data;
        }
        if line.contains("/Ancestors") {
            let title = titles
                .iter()
                .find(|title| line.contains(title["Id"].as_str().unwrap()));
            let mut parent = title.map(|title| title["ParentId"].clone());
            let mut above = Vec::new();
            while let Some(row) = titles
                .iter()
                .chain(libraries)
                .find(|row| Some(&row["Id"]) == parent.as_ref())
            {
                above.push(row.clone());
                parent = Some(row["ParentId"].clone()).filter(|parent| !parent.is_null());
            }
            return above.into();
        }
        if line.contains("/UserItems/Resume") {
            let began =
                |title: &&Value| title["UserData"]["PlaybackPositionTicks"].as_u64() > Some(0);
            return list(
                titles
                    .iter()
                    .filter(began)
                    .filter(within)
                    .cloned()
                    .collect(),
            );
        }
        // Of a film it says nothing: a real server answers for its own rights here.
        if let Some(item) = line.split("/Items/").nth(1)
            && item.get(32..33) == Some(" ")
            && let Some(episode) = titles.iter().find(|title| title["Id"] == item[..32])
            && episode["Type"] == "Episode"
        {
            return episode.clone();
        }
        if let Some(ids) = line.split("/Items?ids=").nth(1) {
            let ids = ids.split('&').next().unwrap();
            let named = |title: &&Value| ids.contains(title["Id"].as_str().unwrap());
            return list(titles.iter().filter(named).cloned().collect());
        }
        if line.contains("/Shows/NextUp") {
            return list(home::next_up(titles.iter().filter(within)));
        }
        if let Some(item) = line.split("/Items/").nth(1)
            && line.contains("/Similar")
        {
            let other = |title: &&Value| title["Type"] == "Movie" && title["Id"] != item[..32];
            return list(titles.iter().filter(other).cloned().collect());
        }
        if line.contains("/Episodes") {
            return list(home::from_episode(line, titles));
        }
        if line.contains("/Items?") {
            let mut rows: Vec<_> = titles.iter().filter(within).cloned().collect();
            home::sort(line, &mut rows);
            let number = |key: &str| {
                let value = line.split(&format!("{key}=")).nth(1)?;
                value.split(['&', ' ']).next()?.parse::<usize>().ok()
            };
            let (start, limit) = (number("startIndex"), number("limit"));
            let part = rows.iter().skip(start.unwrap_or(0));
            let part: Vec<_> = part.take(limit.unwrap_or(rows.len())).cloned().collect();
            return json!({"Items":part,"TotalRecordCount":rows.len()});
        }
        json!({})
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    /// What it was asked to change. Giving a stream back is not about the viewer.
    fn told(&self) -> Vec<String> {
        let mut asked = self.asked();
        asked.retain(|line| {
            !line.starts_with("GET ")
                && !line.contains("/Users/AuthenticateByName")
                && !line.contains("/Videos/ActiveEncodings")
        });
        asked
    }
}

struct Phone {
    client: Arc<Mutex<Jellyfin>>,
    library: LocalLibrary,
}

impl Phone {
    /// Signed in, and under a policy that shows these libraries. `folder` is where places are kept.
    fn new(server: &Server, folder: &Path, chosen: &[u128], private: bool) -> (Self, Value) {
        let mut client = Jellyfin::default();
        window(
            &mut client,
            json!({"action":"login","server":server.address,"username":"a","password":"b"}),
        );
        let client = Arc::new(Mutex::new(client));
        let library = LocalLibrary::new(&client);
        let phone = Self { client, library };
        let reply = phone.shows(folder, chosen, private);
        (phone, reply)
    }

    fn shows(&self, folder: &Path, chosen: &[u128], private: bool) -> Value {
        self.ask(Self::policy(folder, chosen, private))
    }

    fn policy(folder: &Path, chosen: &[u128], private: bool) -> Value {
        let chosen: Vec<_> = chosen.iter().copied().map(hex).collect();
        json!({"action":"visibility","libraries":true,"show_adult":false,
            "private_libraries":[],"allowed_libraries":chosen,"private_session":private,
            "viewing":{"directory":folder}})
    }

    fn ask(&self, request: Value) -> Value {
        window(&mut self.client.lock().unwrap(), request)
    }

    fn answer(&self, question: &Value) -> Value {
        self.library.answer(question.to_string().as_bytes())
    }

    fn browse(&self, node: &str) -> Value {
        self.answer(&json!({"browse":{"node":node}}))
    }

    /// As the app opens a video the viewer tapped in a list.
    fn plays(&self, item: u128) -> Value {
        let chosen =
            self.answer(&json!({"choose":{"item":format!("jellyfin.video.{}", hex(item))}}));
        assert_eq!(chosen["item"], hex(item), "{chosen}");
        self.ask(json!({"action":"tvplay","id":hex(item),"iphone":true,"resume":true}))
    }

    /// As an Apple TV opens a film that goes on, from the place in a list.
    fn goes_on(&self, item: u128, listed: f64) -> Value {
        let chosen =
            self.answer(&json!({"choose":{"item":format!("jellyfin.video.{}", hex(item))}}));
        assert_eq!(chosen["item"], hex(item), "{chosen}");
        self.ask(json!({"action":"tvplay","id":hex(item),"start":listed,
            "phoneResume":{"position":listed}}))
    }

    /// It plays at this position. When it is `stopped` there, that is a second sample: a film
    /// that never played has no place.
    fn watches(&self, place: &Value, position: f64, stopped: bool, finished: bool) -> Value {
        let sample = |stopped: bool| {
            self.ask(
                json!({"action":"observe","stream":place,"position":position,
                "duration":6000.0,"playing":!stopped,"stopped":stopped,
                "finished":finished && stopped}),
            )
        };
        let plays = sample(false);
        if stopped { sample(true) } else { plays }
    }
}

/// How Jellyfin refuses a folder to an account that is signed in.
fn not_permitted() -> String {
    String::from_utf8(crate::jellyfin::tests::NOT_PERMITTED.to_vec()).unwrap()
}

fn films() -> Vec<Value> {
    vec![root(1, "Movies", "movies"), root(3, "Shows", "tvshows")]
}

/// Without a date the server has never seen it played.
fn untouched() -> Vec<Value> {
    vec![
        row(1, FILM, "Low Tide", "Movie"),
        row(1, OTHER_FILM, "High Tide", "Movie"),
    ]
}

#[test]
fn a_film_goes_on_where_it_stopped_on_this_device_and_the_server_is_not_told() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    // Agreed to for Direct Play on a computer. It says nothing about this.
    assert_eq!(
        phone.ask(json!({"action":"consent","enabled":true}))["sync"],
        true
    );
    assert_eq!(
        titles(&phone.browse("jellyfin.movies")),
        ["Low Tide", "High Tide"]
    );
    assert!(titles(&phone.browse("jellyfin.continue")).is_empty());

    let opened = phone.plays(FILM);
    assert_eq!(opened["start"], 0.0);
    assert_eq!(
        (&opened["captions"]["tracks"], &opened["sounds"]),
        (&json!(1), &json!(2))
    );
    assert_eq!(
        phone.watches(&opened["place"], 1500.0, false, false)["saved"],
        true
    );
    assert_eq!(
        phone.watches(&opened["place"], 1800.0, true, false)["saved"],
        true
    );

    let going_on = phone.browse("jellyfin.continue");
    assert_eq!(titles(&going_on), ["Low Tide"]);
    assert_eq!(going_on["items"][0]["progress"], 0.3);
    assert_eq!(phone.browse("jellyfin.movies")["items"][0]["progress"], 0.3);
    let again = phone.plays(FILM);
    assert_eq!(again["start"], 1800.0);
    assert_ne!(again["place"], opened["place"]);

    // To the end: there is nothing to go on with.
    assert_eq!(
        phone.watches(&again["place"], 5990.0, false, false)["saved"],
        true
    );
    phone.watches(&again["place"], 6000.0, true, true);
    assert!(titles(&phone.browse("jellyfin.continue")).is_empty());
    assert_eq!(phone.plays(FILM)["start"], 0.0);

    // A new launch of the app.
    let (later, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    later.browse("jellyfin.movies");
    let other = later.plays(OTHER_FILM);
    later.watches(&other["place"], 600.0, false, false);
    drop(later);
    let (later, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    assert_eq!(titles(&later.browse("jellyfin.continue")), ["High Tide"]);
    assert_eq!(later.plays(OTHER_FILM)["start"], 600.0);
    assert_eq!(server.told(), Vec::<String>::new());
}

#[test]
fn the_later_of_two_places_counts_and_a_phone_of_a_computer_sees_the_servers() {
    let folder = tempfile::tempdir().unwrap();
    let old = "2020-01-01T00:00:00Z";
    let server = Server::start(
        films(),
        vec![
            begun(row(1, FILM, "Low Tide", "Movie"), 1200, old),
            begun(
                row(1, OTHER_FILM, "High Tide", "Movie"),
                2400,
                "2020-01-02T00:00:00Z",
            ),
        ],
    );
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    assert_eq!(
        titles(&phone.browse("jellyfin.continue")),
        ["High Tide", "Low Tide"]
    );
    let film = phone.plays(FILM);
    assert_eq!(film["start"], 1200.0);
    phone.watches(&film["place"], 3000.0, true, false);
    let going_on = phone.browse("jellyfin.continue");
    assert_eq!(
        titles(&going_on),
        ["Low Tide", "High Tide"],
        "the last one first"
    );
    assert_eq!(going_on["items"][0]["progress"], 0.5);
    assert_eq!(phone.plays(FILM)["start"], 3000.0);

    // The same client behind the remote control of a computer lists as it always did.
    let (player, token) = Player::with_library(&phone.client);
    let list = player
        .get("/v1/browse?node=jellyfin.continue", &token)
        .json();
    assert_eq!(titles(&list), ["High Tide", "Low Tide"]);
    assert_eq!(list["items"][1]["progress"], 0.2);

    // It went on somewhere else since.
    server.titles.lock().unwrap()[0] = begun(
        row(1, FILM, "Low Tide", "Movie"),
        4200,
        "2100-01-01T00:00:00Z",
    );
    assert_eq!(
        phone.browse("jellyfin.continue")["items"][0]["progress"],
        0.7
    );
    assert_eq!(phone.plays(FILM)["start"], 4200.0);
}

#[test]
fn a_private_session_neither_reads_nor_writes_a_place() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(
        films(),
        vec![begun(
            row(1, FILM, "Low Tide", "Movie"),
            1200,
            "2020-01-01T00:00:00Z",
        )],
    );
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    phone.browse("jellyfin.movies");
    let film = phone.plays(FILM);
    phone.watches(&film["place"], 3000.0, true, false);
    let documents = || {
        let files = std::fs::read_dir(folder.path()).unwrap();
        let mut files: Vec<_> = files
            .map(|file| std::fs::read(file.unwrap().path()).unwrap())
            .collect();
        files.sort();
        files
    };
    let kept = documents();
    assert_eq!(kept.len(), 1);

    phone.shows(folder.path(), &[1, 3], true);
    assert!(titles(&phone.browse("jellyfin.continue")).is_empty());
    let list = phone.browse("jellyfin.movies");
    assert_eq!(titles(&list), ["Low Tide"]);
    assert!(list["items"][0]["progress"].is_null(), "{list}");
    let film = phone.plays(FILM);
    assert!(film["stream"].is_string());
    assert!(film["place"].is_null() && film["start"].is_null(), "{film}");
    let lost = phone.watches(&json!("okptv://made-up"), 5000.0, true, false);
    assert!(lost["error"].is_string());
    assert_eq!(documents(), kept);

    phone.shows(folder.path(), &[1, 3], false);
    phone.browse("jellyfin.movies");
    assert_eq!(phone.plays(FILM)["start"], 3000.0);
    assert_eq!(server.told(), Vec::<String>::new());
}

#[test]
fn a_tv_without_a_directory_gets_a_file_revision_but_no_local_place() {
    use base64::Engine;
    let server = Server::start(films(), untouched());
    let mut client = Jellyfin::default();
    window(
        &mut client,
        json!({"action":"login","server":server.address,"username":"a","password":"b"}),
    );
    let policy =
        json!({"action":"visibility","private_libraries":[],"show_adult":false,"libraries":true});
    let reply = window(&mut client, policy);
    assert!(reply["choices"].is_null());
    window(
        &mut client,
        json!({"action":"children","root":hex(1),"parent":hex(1),"offset":0,"music":false}),
    );
    let before = server.asked().len();
    let play = json!({"action":"tvplay","id":hex(FILM),"start":12.5,"hdr":true,"safe":false});
    let reply = window(&mut client, play);
    let keys: Vec<_> = reply.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["copied", "fileRevision", "stream", "tracks"]);
    let revision = base64::engine::general_purpose::STANDARD
        .decode(reply["fileRevision"].as_str().unwrap())
        .unwrap();
    assert_eq!(revision.len(), 32);
    let info = format!("GET /Items/{}/PlaybackInfo HTTP/1.1", hex(FILM));
    let asked: Vec<_> = server.asked()[before..]
        .iter()
        .filter(|line| !line.starts_with("GET /Videos/"))
        .cloned()
        .collect();
    assert_eq!(asked, [info]);
}

#[test]
fn a_library_nobody_chose_is_offered_and_shows_nothing() {
    let folder = tempfile::tempdir().unwrap();
    let mut titles_there = untouched();
    titles_there.push(row(2, 21, "Lecture", "Movie"));
    titles_there.push(row(3, EPISODE, "Arrival", "Episode"));
    let mut libraries = films();
    libraries.push(root(2, "Lectures", "movies"));
    libraries.push(root(9, "Adult", "movies"));
    let server = Server::start(libraries, titles_there);
    let search = |phone: &Phone| {
        let found = phone.answer(&json!({"search":{"text":"tide"}}));
        titles(&found)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    let (phone, reply) = Phone::new(&server, folder.path(), &[], false);
    let offered = |reply: &Value| {
        let choices = reply["choices"].as_array().unwrap().iter();
        let choice = |c: &Value| (c["title"].as_str().unwrap().to_owned(), c["shown"] == true);
        choices.map(choice).collect::<Vec<_>>()
    };
    let named = |shown: &[(&str, bool)]| {
        let own = |(name, shown): &(&str, bool)| ((*name).to_owned(), *shown);
        shown.iter().map(own).collect::<Vec<_>>()
    };
    let none = named(&[("Movies", false), ("Shows", false), ("Lectures", false)]);
    assert_eq!(offered(&reply), none, "and nothing about the adult one");
    assert!(reply["libraries"].as_array().unwrap().is_empty());
    for node in ["jellyfin.continue", "jellyfin.movies", "jellyfin.shows"] {
        assert!(titles(&phone.browse(node)).is_empty(), "{node}");
    }
    assert!(search(&phone).is_empty());
    let picture = json!({"artwork":{"path":format!("/v1/artwork?id=jellyfin.{}", hex(FILM))}});
    assert_eq!(phone.answer(&picture)["error"]["code"], "not_found");

    let reply = phone.shows(folder.path(), &[1], false);
    let one = named(&[("Movies", true), ("Shows", false), ("Lectures", false)]);
    assert_eq!(offered(&reply), one);
    assert_eq!(search(&phone), ["Low Tide", "High Tide"]);

    // Everything there is was chosen. Then the server gets another library.
    phone.shows(folder.path(), &[1, 2, 3], false);
    assert_eq!(search(&phone).len(), 4);
    server
        .libraries
        .lock()
        .unwrap()
        .push(root(4, "New", "movies"));
    server
        .titles
        .lock()
        .unwrap()
        .push(row(4, 41, "Tide of War", "Movie"));
    assert_eq!(search(&phone).len(), 4, "before the app has asked again");
    let reply = phone.shows(folder.path(), &[1, 2, 3], false);
    assert_eq!(offered(&reply).last().unwrap(), &("New".to_owned(), false));
    assert_eq!(search(&phone).len(), 4);
    phone.shows(folder.path(), &[1, 2, 3, 4], false);
    assert_eq!(search(&phone).len(), 5);
}

#[test]
fn a_library_that_appears_later_is_hidden_where_everything_else_is_shown() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (phone, reply) = Phone::new(&server, folder.path(), &[1, 3], false);
    let all = reply["choices"].as_array().unwrap().iter();
    assert!(all.clone().count() == 2 && all.clone().all(|choice| choice["shown"] == true));
    let search = || {
        let found = phone.answer(&json!({"search":{"text":"tide"}}));
        titles(&found).len()
    };
    assert_eq!(search(), 2);
    server
        .libraries
        .lock()
        .unwrap()
        .push(root(4, "New", "movies"));
    server
        .titles
        .lock()
        .unwrap()
        .push(row(4, 41, "Tide of War", "Movie"));
    assert_eq!(
        search(),
        2,
        "the app has not even asked for the libraries again"
    );
}

#[test]
fn a_place_is_kept_in_the_file_it_belongs_to() {
    let folder = tempfile::tempdir().unwrap();
    let mut film = row(1, FILM, "Low Tide", "Movie");
    film["MediaSourceCount"] = 2.into();
    let server = Server::start(films(), vec![film]);
    *server.files.lock().unwrap() = vec![file("theatrical"), file("extended")];
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    phone.browse("jellyfin.movies");
    let film = phone.plays(FILM);
    phone.watches(&film["place"], 1800.0, true, false);
    // The server lists its files in another order, and then has lost one.
    *server.files.lock().unwrap() = vec![file("extended"), file("theatrical")];
    assert_eq!(
        phone.browse("jellyfin.continue")["items"][0]["progress"],
        0.3
    );
    assert_eq!(phone.plays(FILM)["start"], 1800.0);
    *server.files.lock().unwrap() = vec![file("extended"), file("third")];
    assert_eq!(phone.plays(FILM)["start"], 0.0);
}

#[test]
fn the_last_word_of_a_closed_player_does_not_move_the_place() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    phone.browse("jellyfin.movies");
    let first = phone.plays(FILM);
    phone.watches(&first["place"], 1200.0, false, false);
    let second = phone.plays(FILM);
    phone.watches(&second["place"], 3000.0, false, false);
    let late = phone.watches(&first["place"], 1201.0, true, false);
    assert!(late["error"].is_string(), "{late}");
    phone.ask(json!({"action":"tvstop"}));
    let late = phone.watches(&second["place"], 10.0, true, false);
    assert!(late["error"].is_string(), "{late}");
    assert_eq!(phone.plays(FILM)["start"], 3000.0);
}

/// This device, where something happens between two questions of a search.
struct Meanwhile {
    client: Arc<Mutex<Jellyfin>>,
    happens: Box<dyn Fn(&mut Jellyfin) + Send + Sync>,
    /// Before which questions, counted from one.
    before: Vec<u64>,
    questions: AtomicU64,
}

impl RemoteHost for Meanwhile {
    fn player(&self) -> PlayerInfo {
        PlayerInfo::default()
    }
    fn addresses(&self) -> Vec<Ipv4Addr> {
        Vec::new()
    }
    fn private_session(&self) -> bool {
        false
    }
    fn state(&self) -> HostState {
        HostState::default()
    }
    fn command(&self, _: Command) {}
    fn play(&self, _: PlayRequest) {}
    fn show_pairing(&self, _: PairingPrompt) {}
    fn hide_pairing(&self, _: &str) {}
    fn jellyfin(&self) -> Option<Arc<Mutex<Jellyfin>>> {
        let question = self.questions.fetch_add(1, Ordering::Relaxed) + 1;
        if self.before.contains(&question) {
            (self.happens)(&mut self.client.lock().unwrap());
        }
        Some(Arc::clone(&self.client))
    }
    fn youtube_account(&self) -> YoutubeAccount {
        YoutubeAccount::SignedOut
    }
    fn features(&self) -> HostFeatures {
        HostFeatures::default()
    }
    fn is_this_device(&self) -> bool {
        true
    }
}

#[test]
fn a_show_of_a_library_that_was_just_hidden_is_not_found() {
    let folder = tempfile::tempdir().unwrap();
    let film = row(1, FILM, "Low Tide", "Movie");
    let show = row(3, 30, "Tide Pools", "Series");
    let server = Server::start(films(), vec![film, show]);
    let search = |before: &[u64], happens: Box<dyn Fn(&mut Jellyfin) + Send + Sync>| {
        let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
        let host = Meanwhile {
            client: Arc::clone(&phone.client),
            happens,
            before: before.to_vec(),
            questions: AtomicU64::new(0),
        };
        let catalogue = catalogue::RemoteCatalogue::new(YoutubeBrowseClient::default());
        catalogue
            .search(&host, "jellyfin", "tide", None)
            .unwrap_or_else(|error| error.document())
    };
    let policy = Phone::policy(folder.path(), &[1], false);
    let hides = || {
        let policy = policy.clone();
        Box::new(move |client: &mut Jellyfin| drop(window(client, policy.clone())))
    };
    assert!(titles(&search(&[], hides())).contains(&"Tide Pools"));
    // One search asks for the shows and then for the films.
    assert_eq!(titles(&search(&[2], hides())), ["Low Tide"]);
    let changing = search(&[2, 4], hides());
    assert_eq!(changing["error"]["code"], "unavailable", "{changing}");

    // The server refuses the shows to the window meanwhile, and to the search from then on.
    let refused = Arc::clone(&server.refused);
    let refuses = move |client: &mut Jellyfin| {
        *refused.lock().unwrap() = vec![format!("parentId={}", hex(3))];
        let shows = json!({"action":"children","root":hex(3),"parent":hex(3),"offset":0,
            "music":false});
        let reply = window(client, shows);
        assert_eq!(reply["accessDenied"], true, "{reply}");
    };
    assert_eq!(titles(&search(&[2], Box::new(refuses))), ["Low Tide"]);
    assert_eq!(titles(&search(&[], hides())), ["Low Tide"]);
}

/// The player is closed because the libraries change, or while they do.
#[test]
fn the_last_place_counts_when_the_libraries_change_over_a_film() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    let places = phone.client.lock().unwrap().places();
    let stops = |place: &Value, position: f64| {
        json!({"action":"observe","stream":place,"position":position,"duration":6000.0,
            "playing":false,"stopped":true,"finished":false})
    };
    let queued = |mut request: Value| {
        let reply = places.ahead(request.to_string().as_bytes()).unwrap();
        assert!(reply["ask"].is_u64(), "{reply}");
        request["ask"] = reply["ask"].clone();
        request
    };
    let goes_on_at = || {
        phone.browse("jellyfin.movies");
        phone.plays(FILM)
    };

    let film = goes_on_at();
    phone.watches(&film["place"], 3000.0, false, false);
    phone.shows(folder.path(), &[1, 3], false);
    let last = phone.ask(stops(&film["place"], 3100.0));
    assert_eq!(last["saved"], true, "{last}");

    // The sample waits behind the choice.
    let film = goes_on_at();
    assert_eq!(film["start"], 3100.0);
    phone.watches(&film["place"], 3200.0, false, false);
    let choice = queued(Phone::policy(folder.path(), &[1, 3], false));
    let last = queued(stops(&film["place"], 3300.0));
    phone.ask(choice);
    let last = phone.ask(last);
    assert_eq!(last["saved"], true, "{last}");

    // Its library is hidden now, so nothing more is kept of it.
    let film = goes_on_at();
    assert_eq!(film["start"], 3300.0);
    phone.watches(&film["place"], 3400.0, false, false);
    phone.shows(folder.path(), &[3], false);
    let last = phone.ask(stops(&film["place"], 3500.0));
    assert!(last["error"].is_string(), "{last}");
    phone.shows(folder.path(), &[1, 3], false);
    assert_eq!(goes_on_at()["start"], 3400.0);
}

#[test]
fn a_file_keeps_its_place_when_another_one_comes_or_goes() {
    let alone = || vec![file("theatrical")];
    let both = || vec![file("extended"), file("theatrical")];
    let title = |files: &[Value]| {
        let mut film = row(1, FILM, "Low Tide", "Movie");
        film["MediaSourceCount"] = files.len().into();
        film
    };
    for (before, after) in [
        (alone(), both()),
        (vec![file("theatrical"), file("extended")], alone()),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let server = Server::start(films(), vec![title(&before)]);
        *server.files.lock().unwrap() = before;
        let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
        phone.browse("jellyfin.movies");
        let film = phone.plays(FILM);
        phone.watches(&film["place"], 1800.0, true, false);

        let now = title(&after);
        *server.titles.lock().unwrap() = vec![now.clone()];
        let only = after.len() == 1;
        *server.files.lock().unwrap() = after;
        phone.browse("jellyfin.movies");
        let film = phone.plays(FILM);
        assert_eq!(film["start"], 1800.0);
        phone.watches(&film["place"], 2400.0, true, false);
        assert_eq!(phone.plays(FILM)["start"], 2400.0);

        // A place of the server is one of the title. It counts only where there is one file.
        *server.titles.lock().unwrap() = vec![begun(now, 4200, "2100-01-01T00:00:00Z")];
        phone.browse("jellyfin.movies");
        let start = if only { 4200.0 } else { 2400.0 };
        assert_eq!(phone.plays(FILM)["start"], start);
    }
}

/// A film whose files change, and a phone that watches it.
struct Files {
    server: Server,
    phone: Phone,
    _folder: tempfile::TempDir,
    file: fn(&str) -> Value,
}

impl Files {
    fn new() -> Self {
        Self::of(file)
    }

    fn of(file: fn(&str) -> Value) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let server = Server::start(films(), untouched());
        let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
        Self {
            server,
            phone,
            _folder: folder,
            file,
        }
    }

    /// The server has these files, and maybe a place later than any that is kept here.
    fn there(&self, files: &[&str], place: Option<u64>) {
        let mut film = row(1, FILM, "Low Tide", "Movie");
        film["MediaSourceCount"] = files.len().into();
        if let Some(seconds) = place {
            film = begun(film, seconds, "2100-01-01T00:00:00Z");
            film["UserData"]["Played"] = (seconds == 0).into();
        }
        *self.server.titles.lock().unwrap() = vec![film];
        *self.server.files.lock().unwrap() = files.iter().copied().map(self.file).collect();
        self.phone.browse("jellyfin.movies");
    }

    /// Only this file is there, and it is watched up to here.
    fn watched(&self, file: &str, position: f64) {
        self.there(&[file], None);
        let film = self.phone.plays(FILM);
        let ended = position == 6000.0;
        self.phone.watches(&film["place"], position, true, ended);
    }

    fn start(&self) -> Value {
        self.phone.plays(FILM)["start"].clone()
    }
}

#[test]
fn a_film_seen_to_its_end_in_any_file_begins_anew() {
    let film = Files::new();
    // Half of it while both files were there, so that its place is known by the same name later.
    film.there(&["theatrical", "extended"], None);
    let half = film.phone.plays(FILM);
    film.phone.watches(&half["place"], 1800.0, true, false);
    film.watched("extended", 6000.0);
    film.there(&["theatrical"], None);
    assert!(titles(&film.phone.browse("jellyfin.continue")).is_empty());
    assert_eq!(film.start(), 0.0);
    film.there(&["theatrical", "extended"], None);
    assert_eq!(film.start(), 0.0);
    // Later than that, the server has a place in one of the two.
    film.there(&["theatrical", "extended"], Some(3000));
    assert_eq!(film.start(), 0.0);
}

#[test]
fn a_later_place_of_the_server_counts_where_there_is_one_file() {
    for position in [1800.0, 6000.0] {
        let film = Files::new();
        film.watched("extended", position);
        film.there(&["theatrical"], Some(3000));
        let going_on = film.phone.browse("jellyfin.continue");
        assert_eq!(going_on["items"][0]["progress"], 0.5);
        assert_eq!(film.start(), 3000.0);
        // Seen to its end there.
        film.there(&["theatrical"], Some(0));
        assert_eq!(film.start(), 0.0);
    }
}

/// #1787: the server has one place for all files of a title. When the last one kept here is from a
/// time with several, a later one of the server can be in the file that went.
#[test]
fn a_later_place_of_the_server_does_not_count_after_a_file_went() {
    let known = |id: &str| {
        let mut file = file(id);
        file["ETag"] = id.into();
        file["Size"] = 7.into();
        file
    };
    for kind in [file, known] {
        let film = Files::of(kind);
        film.there(&["theatrical"], Some(3000));
        assert_eq!(film.start(), 3000.0, "nothing is kept here");
        film.there(&["theatrical", "extended"], None);
        let half = film.phone.plays(FILM);
        film.phone.watches(&half["place"], 1800.0, true, false);
        film.there(&["theatrical"], Some(3000));
        assert_eq!(film.start(), 1800.0);
        // Watched here since, as the only file.
        film.watched("theatrical", 2000.0);
        film.there(&["theatrical"], Some(3000));
        assert_eq!(film.start(), 3000.0);
    }
}

#[test]
fn among_several_files_the_last_one_watched_here_goes_on() {
    let film = Files::new();
    film.watched("theatrical", 1800.0);
    film.watched("extended", 600.0);
    film.there(&["theatrical", "extended"], None);
    assert_eq!(film.start(), 600.0);
    film.there(&["theatrical", "extended"], Some(3000));
    assert_eq!(film.start(), 600.0);
}

#[test]
fn without_the_file_of_its_last_place_a_film_begins_anew() {
    let film = Files::new();
    film.watched("theatrical", 1800.0);
    film.watched("extended", 600.0);
    film.there(&["theatrical"], None);
    assert_eq!(film.start(), 0.0);
    film.there(&["theatrical", "third"], Some(3000));
    assert_eq!(film.start(), 0.0);
}

/// The server still has the place of long ago, because nobody told it of the end.
#[test]
fn what_was_seen_to_its_end_here_is_not_offered_to_go_on_with() {
    let folder = tempfile::tempdir().unwrap();
    let old = "2020-01-01T00:00:00Z";
    let film = begun(row(1, FILM, "Low Tide", "Movie"), 1200, old);
    let server = Server::start(films(), vec![film]);
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    assert_eq!(titles(&phone.browse("jellyfin.continue")), ["Low Tide"]);
    let film = phone.plays(FILM);
    phone.watches(&film["place"], 6000.0, true, true);
    assert!(titles(&phone.browse("jellyfin.continue")).is_empty());
    assert_eq!(phone.plays(FILM)["start"], 0.0);
}

/// #1817: what is neither for films nor for shows was offered after the sign-in and then listed nowhere.
#[test]
fn every_chosen_library_with_videos_can_be_opened_and_other_kinds_are_not_offered() {
    let folder = tempfile::tempdir().unwrap();
    let mut libraries = films();
    libraries.extend([
        root(4, "Home Videos", "homevideos"),
        root(5, "Songs", "music"),
        root(8, "Holograms", "holograms"),
        root(7, "Collections", "boxsets"),
        json!({"Id":hex(6),"Name":"Everything","Type":"CollectionFolder"}),
    ]);
    let server = Server::start(libraries, vec![row(4, 41, "Garden", "Video")]);
    let (phone, offered) = Phone::new(&server, folder.path(), &[1, 4, 5, 7, 8], false);
    let offered: Vec<_> = offered["choices"].as_array().unwrap().iter().collect();
    let names: Vec<_> = offered
        .iter()
        .map(|it| it["title"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "Movies",
            "Shows",
            "Home Videos",
            "Collections",
            "Everything"
        ]
    );

    let top = phone.answer(&json!({"browse":{}}));
    assert_eq!(
        titles(&top),
        [
            "Continue watching",
            "Movies",
            "TV shows",
            "Home Videos",
            "Collections"
        ]
    );
    let home = &top["items"][3];
    assert_eq!(
        (&home["type"], &home["role"]),
        (&json!("folder"), &json!("library"))
    );
    let inside = phone.browse(home["id"].as_str().unwrap());
    assert_eq!(
        (titles(&inside), &inside["title"]),
        (vec!["Garden"], &json!("Home Videos"))
    );
    assert!(phone.plays(41)["place"].is_string());

    // The mixed one was not chosen, and its id opens nothing.
    let hidden = phone.browse(&format!("jellyfin.folder.{0}.{0}", hex(6)));
    assert_eq!(hidden["error"]["code"], "not_found");
}

const GARDEN: u128 = 41;
const BEACH: u128 = 42;

/// Films, and home videos beside them.
fn with_home_videos() -> Vec<Value> {
    let mut libraries = films();
    libraries.push(root(4, "Home Videos", "homevideos"));
    libraries
}

/// A phone that controls a computer, which shows everything but these libraries.
struct Remote {
    player: Player,
    token: String,
    client: Arc<Mutex<Jellyfin>>,
}

impl Remote {
    fn new(server: &Server, hidden: &[u128], adult: bool) -> Self {
        let mut client = Jellyfin::default();
        window(
            &mut client,
            json!({"action":"login","server":server.address,"username":"a","password":"b"}),
        );
        let client = Arc::new(Mutex::new(client));
        let (player, token) = Player::with_library(&client);
        let remote = Self {
            player,
            token,
            client,
        };
        remote.shows(hidden, adult);
        remote
    }

    fn shows(&self, hidden: &[u128], adult: bool) {
        let hidden: Vec<_> = hidden.iter().copied().map(hex).collect();
        let policy = json!({"action":"visibility","libraries":true,"show_adult":adult,
            "private_libraries":hidden});
        let reply = window(&mut self.client.lock().unwrap(), policy);
        assert!(reply["error"].is_null(), "{reply}");
    }

    /// The libraries that are neither for films nor for shows.
    fn others(&self) -> Vec<String> {
        let top = self.player.get("/v1/browse", &self.token).json();
        let items = top["items"].as_array().unwrap().iter();
        items
            .filter(|item| item["role"] == "library")
            .map(|item| item["title"].as_str().unwrap().to_owned())
            .collect()
    }

    fn opens(&self, library: u128, folder: u128) -> Result<Vec<String>, u16> {
        let answer = self.player.get(&folder_node(library, folder), &self.token);
        let page = answer.json();
        match answer.status {
            200 => Ok(titles(&page).into_iter().map(str::to_owned).collect()),
            status => Err(status),
        }
    }

    fn finds(&self) -> Vec<String> {
        let found = self
            .player
            .get("/v1/search?source=jellyfin&q=a", &self.token);
        assert_eq!(found.status, 200);
        let found = found.json();
        titles(&found).into_iter().map(str::to_owned).collect()
    }

    fn plays(&self, item: u128) -> bool {
        self.player.taps(&self.token, item) == 202
    }
}

/// #1817: the libraries that a phone lists now follow the rules of the others.
#[test]
fn a_hidden_library_of_home_videos_is_neither_listed_nor_found_nor_opened() {
    let mut libraries = with_home_videos();
    libraries.push(root(6, "Adult", "homevideos"));
    let server = Server::start(
        libraries,
        vec![
            row(1, FILM, "Low Tide", "Movie"),
            row(4, GARDEN, "Garden", "Video"),
            row(6, BEACH, "Beach", "Video"),
        ],
    );
    let remote = Remote::new(&server, &[], true);
    assert_eq!(remote.others(), ["Home Videos", "Adult"]);
    assert_eq!(remote.opens(4, 4).unwrap(), ["Garden"]);
    assert_eq!(remote.opens(6, 6).unwrap(), ["Beach"]);
    assert_eq!(remote.finds(), ["Low Tide", "Garden", "Beach"]);
    assert!(remote.plays(GARDEN) && remote.plays(BEACH));

    // "Show adult content" off, and the other one hidden by its owner.
    remote.shows(&[4], false);
    assert!(remote.others().is_empty());
    assert_eq!(
        (remote.opens(4, 4), remote.opens(6, 6)),
        (Err(404), Err(404))
    );
    assert_eq!(remote.finds(), ["Low Tide"]);
    assert!(!remote.plays(GARDEN) && !remote.plays(BEACH));
    assert!(remote.plays(FILM));
}

#[test]
fn a_marked_video_and_a_marked_folder_stay_out_of_home_videos() {
    let folder = |n: u128, name: &str| {
        let mut folder = row(4, n, name, "Folder");
        folder["IsFolder"] = true.into();
        folder
    };
    let mut marked = row(4, BEACH, "Beach", "Video");
    marked["OfficialRating"] = "XXX".into();
    let mut nested = row(50, 44, "Pool", "Video");
    nested["CustomRating"] = "Adult".into();
    let server = Server::start(
        with_home_videos(),
        vec![
            row(4, GARDEN, "Garden", "Video"),
            marked,
            folder(50, "Summer"),
            folder(51, "Adult"),
            row(50, 45, "Picnic", "Video"),
            nested,
            row(51, 46, "Attic", "Video"),
        ],
    );
    let remote = Remote::new(&server, &[], true);
    assert_eq!(
        remote.opens(4, 4).unwrap(),
        ["Garden", "Beach", "Summer", "Adult"]
    );
    assert_eq!(remote.opens(4, 50).unwrap(), ["Picnic", "Pool"]);
    assert_eq!(remote.opens(4, 51).unwrap(), ["Attic"]);

    remote.shows(&[], false);
    assert_eq!(remote.opens(4, 4).unwrap(), ["Garden", "Summer"]);
    assert_eq!(remote.opens(4, 50).unwrap(), ["Picnic"]);
    assert_eq!(remote.opens(4, 51), Err(404));
    assert!(!remote.plays(BEACH) && !remote.plays(44) && !remote.plays(46));
}

#[test]
fn collections_reveal_only_sets_with_visible_members() {
    let within = |mut film: Value| {
        film["In"] = hex(70).into();
        film
    };
    let mut saga = row(7, 70, "Saga", "BoxSet");
    saga["IsFolder"] = true.into();
    let mut libraries = films();
    libraries.extend([
        root(2, "Lectures", "movies"),
        root(7, "Collections", "boxsets"),
    ]);
    let server = Server::start(
        libraries,
        vec![
            saga,
            within(row(1, FILM, "Low Tide", "Movie")),
            within(row(2, OTHER_FILM, "Lecture", "Movie")),
        ],
    );
    let remote = Remote::new(&server, &[], true);
    assert_eq!(remote.others(), ["Collections"]);
    assert_eq!(remote.opens(7, 7).unwrap(), ["Saga"]);
    assert_eq!(remote.opens(7, 70).unwrap(), ["Low Tide", "Lecture"]);

    remote.shows(&[2], false);
    assert_eq!(remote.others(), ["Collections"]);
    assert_eq!(remote.opens(7, 7).unwrap(), ["Saga"]);
    assert_eq!(remote.opens(7, 70).unwrap(), ["Low Tide"]);
    assert!(!remote.plays(OTHER_FILM));
    remote.shows(&[1, 2], false);
    assert!(remote.opens(7, 7).unwrap().is_empty());
    assert_eq!(remote.opens(7, 70), Err(404));
}

/// #1864: a first phone page of collections that none can be checked does not
/// lose its missing count when the core reads on to the second page by itself.
#[test]
fn collections_missing_is_added_up_over_the_pages_one_answer_read() {
    let mut rows: Vec<Value> = (100..136)
        .map(|n| {
            let mut set = row(7, n, &format!("Unchecked {n}"), "BoxSet");
            set["IsFolder"] = true.into();
            set
        })
        .collect();
    let mut saga = row(7, 200, "Saga", "BoxSet");
    saga["IsFolder"] = true.into();
    rows.push(saga);
    let mut film = row(1, FILM, "Low Tide", "Movie");
    film["In"] = hex(200).into();
    rows.push(film);
    let mut libraries = films();
    libraries.push(root(7, "Collections", "boxsets"));
    let server = Server::start(libraries, rows);
    for n in 100..136 {
        server.refused.lock().unwrap().push(hex(n));
    }
    let remote = Remote::new(&server, &[], false);
    let page = remote.player.get(&folder_node(7, 7), &remote.token).json();
    assert_eq!(titles(&page), ["Saga"], "{page}");
    assert_eq!(
        page["missing"], "Could not check 36 collections. Try again.",
        "{page}"
    );
}

/// A collection can also lie in a library itself, and gather films from the others.
#[test]
fn a_collection_among_home_videos_leaves_out_a_film_that_nothing_proves() {
    let within = |mut film: Value| {
        film["In"] = hex(70).into();
        film
    };
    let mut saga = row(4, 70, "Saga", "BoxSet");
    saga["IsFolder"] = true.into();
    let mut libraries = with_home_videos();
    libraries.push(root(2, "Lectures", "movies"));
    let server = Server::start(
        libraries,
        vec![
            saga,
            within(row(1, FILM, "Low Tide", "Movie")),
            // In a folder of its library, which the server does not lead back to it.
            within(row(90, OTHER_FILM, "Lecture", "Movie")),
        ],
    );
    let remote = Remote::new(&server, &[], true);
    assert_eq!(remote.opens(4, 4).unwrap(), ["Saga"]);
    assert_eq!(remote.opens(4, 70).unwrap(), ["Low Tide", "Lecture"]);

    remote.shows(&[2], false);
    assert_eq!(remote.opens(4, 4).unwrap(), ["Saga"]);
    assert_eq!(remote.opens(4, 70).unwrap(), ["Low Tide"]);
    assert!(!remote.plays(OTHER_FILM) && remote.plays(FILM));
}

#[test]
fn a_library_of_home_videos_that_the_server_refuses_is_closed_and_the_films_are_not() {
    let mut summer = row(4, 50, "Summer", "Folder");
    summer["IsFolder"] = true.into();
    let server = Server::start(
        with_home_videos(),
        vec![
            row(1, FILM, "Low Tide", "Movie"),
            summer,
            row(50, GARDEN, "Garden", "Video"),
        ],
    );
    let remote = Remote::new(&server, &[], false);
    assert_eq!(remote.opens(4, 4).unwrap(), ["Summer"]);
    assert_eq!(remote.opens(4, 50).unwrap(), ["Garden"]);
    server.refused.lock().unwrap().push(hex(4));
    assert_eq!(remote.opens(4, 4), Err(503));
    assert_eq!(remote.opens(4, 50), Err(404));
    assert!(!remote.plays(GARDEN));
    let films = remote
        .player
        .get("/v1/browse?node=jellyfin.movies", &remote.token);
    assert_eq!(titles(&films.json()), ["Low Tide"]);
    assert!(remote.plays(FILM));
}

#[test]
fn a_home_video_in_a_private_session_shows_and_leaves_no_place() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(with_home_videos(), vec![row(4, GARDEN, "Garden", "Video")]);
    let library = format!("jellyfin.folder.{0}.{0}", hex(4));
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 4], false);
    phone.browse(&library);
    let video = phone.plays(GARDEN);
    phone.watches(&video["place"], 3000.0, true, false);
    assert_eq!(phone.browse(&library)["items"][0]["progress"], 0.5);

    phone.shows(folder.path(), &[1, 4], true);
    let list = phone.browse(&library);
    assert_eq!(titles(&list), ["Garden"]);
    assert!(list["items"][0]["progress"].is_null(), "{list}");
    let video = phone.plays(GARDEN);
    assert!(video["stream"].is_string());
    assert!(
        video["place"].is_null() && video["start"].is_null(),
        "{video}"
    );
}

/// The film has no mark of its own, and only the folder above it is hidden.
#[test]
fn a_collection_among_home_videos_leaves_out_a_film_of_a_hidden_folder() {
    let folder = |parent: u128, n: u128, name: &str, kind: &str| {
        let mut folder = row(parent, n, name, kind);
        folder["IsFolder"] = true.into();
        folder
    };
    let within = |mut film: Value| {
        film["In"] = hex(70).into();
        film
    };
    let server = Server::start(
        with_home_videos(),
        vec![
            folder(4, 70, "Saga", "BoxSet"),
            folder(1, 51, "Adult", "Folder"),
            folder(1, 52, "Harbour", "Folder"),
            within(row(1, FILM, "Low Tide", "Movie")),
            within(row(52, OTHER_FILM, "High Tide", "Movie")),
            within(row(51, 13, "Secret", "Movie")),
        ],
    );
    let remote = Remote::new(&server, &[], true);
    assert_eq!(remote.opens(4, 4).unwrap(), ["Saga"]);
    assert_eq!(
        remote.opens(4, 70).unwrap(),
        ["Low Tide", "High Tide", "Secret"]
    );
    remote.shows(&[], false);
    assert_eq!(remote.opens(4, 4).unwrap(), ["Saga"]);
    assert_eq!(remote.opens(4, 70).unwrap(), ["Low Tide", "High Tide"]);
    assert!(!remote.plays(13) && remote.plays(FILM) && remote.plays(OTHER_FILM));
}

#[test]
fn videos_beside_photos_are_found() {
    let photo = |parent: u128, n: u128| {
        let mut photo = row(parent, n, "Photo", "Photo");
        photo["MediaType"] = "Photo".into();
        photo
    };
    let mut album = row(4, 60, "Summer", "PhotoAlbum");
    album["IsFolder"] = true.into();
    // More photos than two pages have, before the first video and between the two.
    let mut titles: Vec<_> = (1000..1080).map(|n| photo(4, n)).collect();
    titles.extend([album, row(4, GARDEN, "Garden", "Video")]);
    titles.extend((1100..1180).map(|n| photo(4, n)));
    titles.extend([
        row(4, BEACH, "Beach", "Video"),
        photo(60, 1200),
        row(60, 43, "Boat", "Video"),
    ]);
    let server = Server::start(with_home_videos(), titles);
    let folder = tempfile::tempdir().unwrap();
    let (phone, _) = Phone::new(&server, folder.path(), &[1, 4], false);
    let library = format!("jellyfin.folder.{0}.{0}", hex(4));

    let first = phone.browse(&library);
    assert_eq!(super::titles(&first), ["Summer", "Garden"]);
    let next = first["next"].as_str().unwrap();
    let second = phone.answer(&json!({"browse":{"node":library,"cursor":next}}));
    assert_eq!(super::titles(&second), ["Beach"]);
    assert!(second["next"].is_null());
    let album = phone.browse(first["items"][0]["id"].as_str().unwrap());
    assert_eq!(super::titles(&album), ["Boat"]);
    assert!(phone.plays(43)["place"].is_string());
}

fn pictured(delay: u64) -> Server {
    let mut films_with_covers = untouched();
    films_with_covers[0]["ImageTags"] = json!({"Primary":"first"});
    films_with_covers[0]["BackdropImageTags"] = json!(["scene"]);
    let server = Server::start(films(), films_with_covers);
    server.image_delay.store(delay, Ordering::Relaxed);
    server
}

fn wait_for_images(server: &Server, count: usize) {
    let until = Instant::now() + Duration::from_secs(10);
    while server
        .asked()
        .iter()
        .filter(|line| line.contains("/Images/"))
        .count()
        < count
    {
        assert!(Instant::now() < until, "{:?}", server.asked());
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn picture_wait_does_not_hold_play_or_continue() {
    let folder = tempfile::tempdir().unwrap();
    let server = pictured(5000);
    let (phone, _) = Phone::new(&server, folder.path(), &[1], false);
    let page = phone.browse("jellyfin.movies");
    let path = &page["items"][0]["artwork"];
    assert!(path.is_string(), "{page}");
    phone.answer(&json!({"choose":{"item":page["items"][0]["id"]}}));
    std::thread::scope(|scope| {
        let wide = scope.spawn(|| {
            Jellyfin::shared_request(
                &phone.client,
                json!({"action":"backdrop","id":hex(FILM)})
                    .to_string()
                    .as_bytes(),
            )
        });
        let cover = scope.spawn(|| phone.answer(&json!({"artwork":{"path":path}})));
        wait_for_images(&server, 2);
        let start = Instant::now();
        assert!(phone.browse("jellyfin.continue")["items"].is_array());
        assert_eq!(phone.plays(FILM)["start"], 0.0);
        assert!(start.elapsed() < Duration::from_secs(3));
        assert!(wide.join().unwrap()["images"][hex(FILM)].is_string());
        assert!(cover.join().unwrap()["jpeg"].is_string());
    });
}

#[test]
fn picture_wait_rechecks_access_before_saving() {
    for change in ["policy", "sign_out", "another_account"] {
        let folder = tempfile::tempdir().unwrap();
        let server = pictured(550);
        let (phone, _) = Phone::new(&server, folder.path(), &[1], false);
        let page = phone.browse("jellyfin.movies");
        let path = &page["items"][0]["artwork"];
        std::thread::scope(|scope| {
            let cover = scope.spawn(|| phone.answer(&json!({"artwork":{"path":path}})));
            wait_for_images(&server, 1);
            match change {
                "policy" => {
                    phone.shows(folder.path(), &[], false);
                }
                "sign_out" => {
                    phone.client.lock().unwrap().sign_out().now();
                }
                _ => {
                    phone.ask(json!({"action":"login","server":server.address,"username":"b","password":"c"}));
                }
            }
            assert!(cover.join().unwrap()["jpeg"].is_null());
        });
        let cache = folder.path().join("jellyfin-posters-v1");
        if cache.exists() {
            for bucket in cache.read_dir().unwrap() {
                assert_eq!(bucket.unwrap().path().read_dir().unwrap().count(), 0);
            }
        }
    }
}

#[test]
fn picture_wait_is_bounded_across_batches_and_local_browsing() {
    let folder = tempfile::tempdir().unwrap();
    let server = pictured(220);
    let (phone, _) = Phone::new(&server, folder.path(), &[1], false);
    let page = phone.browse("jellyfin.movies");
    let chosen = phone.answer(&json!({"choose":{"item":page["items"][0]["id"]}}));
    let id = chosen["item"].as_str().unwrap();
    std::thread::scope(|scope| {
        let covers = || {
            Jellyfin::shared_request(
                &phone.client,
                json!({"action":"artworks","ids":vec![id; 6]})
                    .to_string()
                    .as_bytes(),
            )
        };
        let batch = scope.spawn(covers);
        let next = scope.spawn(covers);
        let wide = scope.spawn(|| phone.answer(&json!({"backdrop":{"item":id}})));
        assert!(next.join().unwrap()["images"][id].is_string());
        assert!(batch.join().unwrap()["images"][id].is_string());
        assert!(wide.join().unwrap()["jpeg"].is_string());
    });
    assert!((1..=7).contains(&server.image_peak.load(Ordering::SeqCst)));
}

#[test]
fn picture_wait_keeps_other_covers_when_one_title_leaves_the_shelf() {
    let folder = tempfile::tempdir().unwrap();
    let server = pictured(500);
    server.titles.lock().unwrap()[1]["ImageTags"] = json!({"Primary":"second"});
    let (phone, _) = Phone::new(&server, folder.path(), &[1], false);
    let list = json!({"action":"recent","browse":true});
    assert_eq!(
        phone.ask(list.clone())["items"].as_array().unwrap().len(),
        2
    );
    std::thread::scope(|scope| {
        let batch = scope.spawn(|| {
            Jellyfin::shared_request(
                &phone.client,
                json!({"action":"artworks","ids":[hex(FILM),hex(OTHER_FILM)]})
                    .to_string()
                    .as_bytes(),
            )
        });
        wait_for_images(&server, 2);
        server.titles.lock().unwrap().remove(0);
        assert_eq!(phone.ask(list)["items"].as_array().unwrap().len(), 1);
        let result = batch.join().unwrap();
        assert!(result["images"][hex(FILM)].is_null());
        assert!(result["images"][hex(OTHER_FILM)].is_string(), "{result}");
    });
}

#[test]
fn picture_wait_reports_a_server_outage_instead_of_a_missing_poster() {
    let folder = tempfile::tempdir().unwrap();
    let server = pictured(u64::MAX);
    let (phone, _) = Phone::new(&server, folder.path(), &[1], false);
    let page = phone.browse("jellyfin.movies");
    let response = phone.answer(&json!({"artwork":{"path":page["items"][0]["artwork"]}}));
    assert_eq!(response["error"]["code"], "unavailable", "{response}");
}

#[test]
fn picture_wait_a_refused_image_does_not_expire_the_library() {
    let folder = tempfile::tempdir().unwrap();
    let server = pictured(0);
    server.refused.lock().unwrap().push("/Images/".into());
    let (phone, _) = Phone::new(&server, folder.path(), &[1], false);
    let page = phone.browse("jellyfin.movies");
    phone.answer(&json!({"choose":{"item":page["items"][0]["id"]}}));
    let response = Jellyfin::shared_request(
        &phone.client,
        json!({"action":"artwork","id":hex(FILM)})
            .to_string()
            .as_bytes(),
    );
    assert!(response["image"].is_null());
    assert_ne!(response["expired"], true);
    assert_eq!(
        titles(&phone.browse("jellyfin.movies")),
        ["Low Tide", "High Tide"]
    );
}

#[test]
#[ignore = "manual comparison of desktop artwork latency"]
fn first_24_posters() {
    for delay in [50, 300] {
        for shared in [false, true] {
            let folder = tempfile::tempdir().unwrap();
            let server = pictured(delay);
            let ids: Vec<_> = (100..124).map(hex).collect();
            *server.titles.lock().unwrap() = (100..124)
                .map(|i| {
                    let mut film = row(1, i, &format!("Title {i}"), "Movie");
                    film["ImageTags"] = json!({"Primary":hex(i)});
                    film
                })
                .collect();
            let (phone, _) = Phone::new(&server, folder.path(), &[1], false);
            let page = phone.ask(json!({"action":"movies","browse":true}));
            assert_eq!(page["items"].as_array().map(Vec::len), Some(24), "{page}");
            let start = Instant::now();
            for batch in ids.chunks(6) {
                let request = json!({"action":"artworks","ids":batch});
                let reply = if shared {
                    Jellyfin::shared_request(&phone.client, request.to_string().as_bytes())
                } else {
                    phone.ask(request)
                };
                assert_eq!(
                    reply["images"].as_object().map(|images| images.len()),
                    Some(6),
                    "{reply}"
                );
            }
            eprintln!(
                "delay={delay} shared={shared} elapsed={:?} peak={}",
                start.elapsed(),
                server.image_peak.load(Ordering::Relaxed)
            );
        }
    }
}

const LATER: &str = "2099-01-01T00:00:00Z";

#[test]
fn an_apple_tv_goes_on_at_the_last_place_of_its_own_and_the_servers() {
    let folder = tempfile::tempdir().unwrap();
    let film = |seconds, date| begun(row(1, FILM, "Low Tide", "Movie"), seconds, date);
    let server = Server::start(films(), vec![film(1200, "2020-01-01T00:00:00Z")]);
    let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    tv.browse("jellyfin.continue");
    // Nothing was watched here yet.
    let opened = tv.goes_on(FILM, 1200.0);
    assert_eq!(opened["start"], 1200.0);
    tv.watches(&opened["place"], 1800.0, true, false);
    // The list on the screen is from before that.
    assert_eq!(tv.goes_on(FILM, 1200.0)["start"], 1800.0);
    // The server does not answer for this one: what is kept here is known all the same.
    server.busy.lock().unwrap().push("/UserData".into());
    assert_eq!(tv.goes_on(FILM, 1200.0)["start"], 1800.0);
    server.busy.lock().unwrap().clear();
    // Another device went on with it, and no list was read since.
    *server.titles.lock().unwrap() = vec![film(2400, LATER)];
    assert_eq!(tv.goes_on(FILM, 1200.0)["start"], 2400.0);
    // It was seen to its end there.
    let mut seen = film(0, LATER);
    seen["UserData"]["Played"] = true.into();
    *server.titles.lock().unwrap() = vec![seen];
    assert_eq!(tv.goes_on(FILM, 1200.0)["start"], 0.0);
    assert_eq!(server.told(), Vec::<String>::new());
}

/// The film was begun again. What counts is when, and not how far.
#[test]
fn an_apple_tv_goes_on_at_a_later_place_that_is_nearer() {
    let film = |seconds, date| begun(row(1, FILM, "Low Tide", "Movie"), seconds, date);
    // On another device, after it was watched further here.
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    tv.browse("jellyfin.movies");
    let opened = tv.goes_on(FILM, 0.0);
    tv.watches(&opened["place"], 2400.0, true, false);
    *server.titles.lock().unwrap() = vec![film(1200, "2020-01-01T00:00:00Z")];
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 2400.0);
    *server.titles.lock().unwrap() = vec![film(1200, LATER)];
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 1200.0);

    // Here, after it was watched further on another device.
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), vec![film(2400, "2020-01-01T00:00:00Z")]);
    let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    tv.browse("jellyfin.continue");
    let opened = tv.goes_on(FILM, 2400.0);
    assert_eq!(opened["start"], 2400.0);
    tv.watches(&opened["place"], 2300.0, true, false);
    let opened = tv.goes_on(FILM, 2400.0);
    assert_eq!(opened["start"], 2300.0);
    // A short look at a place far before it does not move it. That takes three minutes of watching.
    tv.watches(&opened["place"], 1200.0, true, false);
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 2300.0);
    server.busy.lock().unwrap().push("/UserData".into());
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 2300.0);
}

#[test]
fn an_apple_tv_goes_on_after_a_new_launch_and_not_after_the_end() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    tv.browse("jellyfin.movies");
    let opened = tv.goes_on(FILM, 0.0);
    tv.watches(&opened["place"], 1500.0, true, false);
    drop(tv);
    let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    assert_eq!(titles(&tv.browse("jellyfin.continue")), ["Low Tide"]);
    let opened = tv.goes_on(FILM, 1500.0);
    assert_eq!(opened["start"], 1500.0);
    tv.watches(&opened["place"], 6000.0, true, true);
    assert!(titles(&tv.browse("jellyfin.continue")).is_empty());
    assert_eq!(tv.goes_on(FILM, 1500.0)["start"], 0.0);

    // What is watched in a private session leaves nothing, and shows nothing from before.
    tv.browse("jellyfin.movies");
    let other = tv.goes_on(OTHER_FILM, 0.0);
    tv.watches(&other["place"], 600.0, true, false);
    let files = || std::fs::read_dir(folder.path()).unwrap().count();
    let before = files();
    tv.shows(folder.path(), &[1, 3], true);
    tv.browse("jellyfin.movies");
    let hidden = tv.goes_on(OTHER_FILM, 600.0);
    assert_eq!(
        (&hidden["start"], &hidden["place"]),
        (&json!(0.0), &Value::Null)
    );
    assert_eq!(files(), before);
}

#[test]
fn an_apple_tv_takes_a_place_only_for_the_file_it_belongs_to() {
    let folder = tempfile::tempdir().unwrap();
    let mut film = begun(
        row(1, FILM, "Low Tide", "Movie"),
        2400,
        "2020-01-01T00:00:00Z",
    );
    film["MediaSourceCount"] = 2.into();
    let server = Server::start(films(), vec![film.clone()]);
    *server.files.lock().unwrap() = vec![file("theatrical"), file("extended")];
    let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    tv.browse("jellyfin.movies");
    // The server does not say of which file its place is.
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 0.0);
    film["UserData"]["MediaSourceId"] = "extended".into();
    *server.titles.lock().unwrap() = vec![film.clone()];
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 0.0);
    film["UserData"]["MediaSourceId"] = "theatrical".into();
    *server.titles.lock().unwrap() = vec![film];
    let opened = tv.goes_on(FILM, 2400.0);
    assert_eq!(opened["start"], 2400.0);
    tv.watches(&opened["place"], 3000.0, true, false);
    // The server lists its files in another order, and then has lost the one that was watched.
    *server.files.lock().unwrap() = vec![file("extended"), file("theatrical")];
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 3000.0);
    *server.files.lock().unwrap() = vec![file("extended"), file("third")];
    assert_eq!(tv.goes_on(FILM, 2400.0)["start"], 0.0);
}

fn tv_resume_without_server_row(server_data: Value, finished: bool) {
    for (root, id, name, kind) in [
        (1, FILM, "Low Tide", "Movie"),
        (3, EPISODE, "Arrival", "Episode"),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let title = row(root, id, name, kind);
        let earlier = begun(title.clone(), 300, "2019-01-01T00:00:00Z");
        let server = Server::start(films(), vec![earlier]);
        let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
        assert_eq!(titles(&tv.browse("jellyfin.continue")), [name]);
        let opened = tv.goes_on(id, 300.0);
        tv.watches(&opened["place"], 1500.0, true, false);
        assert_eq!(titles(&tv.browse("jellyfin.continue")), [name]);
        let mut changed = title.clone();
        if !server_data.is_null() {
            changed["UserData"] = server_data.clone();
        }
        *server.titles.lock().unwrap() = vec![changed];
        let shelf = tv.browse("jellyfin.continue");
        let start = tv.goes_on(id, 1500.0)["start"].clone();
        if finished {
            assert!(titles(&shelf).is_empty(), "{kind}: {shelf}");
            assert_eq!(start, 0.0);
        } else {
            assert_eq!(titles(&shelf), [name]);
            assert_eq!(shelf["items"][0]["progress"], 0.25);
            assert_eq!(start, 1500.0);
        }
    }
}

fn completed_elsewhere(date: &str) -> Value {
    json!({"Played":true,"PlaybackPositionTicks":0,"LastPlayedDate":date})
}

#[test]
fn tv_resume_after_completion_elsewhere() {
    tv_resume_without_server_row(completed_elsewhere(LATER), true);
}

#[test]
fn tv_resume_after_old_completion_elsewhere() {
    tv_resume_without_server_row(completed_elsewhere("2020-01-01T00:00:00Z"), false);
}

#[test]
fn tv_resume_after_missing_user_data() {
    tv_resume_without_server_row(Value::Null, false);
}

#[test]
fn tv_resume_after_restarting_a_completed_title_here() {
    for (root, id, name, kind) in [
        (1, FILM, "Low Tide", "Movie"),
        (3, EPISODE, "Arrival", "Episode"),
    ] {
        let folder = tempfile::tempdir().unwrap();
        let title = begun(row(root, id, name, kind), 300, "2019-01-01T00:00:00Z");
        let server = Server::start(films(), vec![title]);
        let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
        assert_eq!(titles(&tv.browse("jellyfin.continue")), [name]);
        server.titles.lock().unwrap()[0]["UserData"] = completed_elsewhere("2020-01-01T00:00:00Z");
        let opened = tv.goes_on(id, 300.0);
        assert_eq!(opened["start"], 0.0);
        tv.watches(&opened["place"], 600.0, true, false);
        let shelf = tv.browse("jellyfin.continue");
        assert_eq!(titles(&shelf), [name]);
        assert_eq!(shelf["items"][0]["progress"], 0.1);
        assert_eq!(tv.goes_on(id, 0.0)["start"], 600.0);
    }
}

#[test]
fn desktop_home_after_completion_elsewhere() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (tv, _) = Phone::new(&server, folder.path(), &[1, 3], false);
    tv.browse("jellyfin.movies");
    let opened = tv.goes_on(FILM, 0.0);
    tv.watches(&opened["place"], 1500.0, true, false);
    let home = || tv.ask(json!({"action":"history"}))["home"]["continuing"].clone();
    assert_eq!(home()[0]["position"], 1500.0);
    server.titles.lock().unwrap()[0]["UserData"] = completed_elsewhere(LATER);
    assert_eq!(home(), json!([]));
}

/// A device with several accounts removes the places of one of them by it (#2028).
#[test]
fn the_document_with_the_places_of_an_account_is_named() {
    let folder = tempfile::tempdir().unwrap();
    let server = Server::start(films(), untouched());
    let (phone, reply) = Phone::new(&server, folder.path(), &[1, 3], false);
    phone.browse("jellyfin.movies");
    let film = phone.plays(FILM);
    phone.watches(&film["place"], 600.0, true, false);
    let files = std::fs::read_dir(folder.path()).unwrap();
    let files: Vec<_> = files.map(|file| file.unwrap().file_name()).collect();
    assert_eq!(files, [reply["document"].as_str().unwrap()]);
    assert!(phone.shows(folder.path(), &[1, 3], true)["document"].is_null());
}
