//! Several accounts on one player, and phones that may see some of them (#2028).
use super::*;
use std::io::{BufRead, BufReader};
use std::net::TcpListener;

const SERVER: u128 = 22;
const HOUSE: (&str, u128) = ("House", 21);
const ADA: (&str, u128) = ("Ada", 23);
const FILM: u128 = 11;
const EPISODE: u128 = 31;
const THIRD: &str = "6f0c2b52-7a4f-4b86-9f7a-0e6f3a1f1c03";

/// Each code with the account that has approved it.
type Codes = Vec<(String, Option<String>)>;

/// A server with several accounts and Quick Connect. A token is the name of its account.
struct Server {
    address: String,
    /// The codes that were given out, and who has approved them.
    codes: Arc<Mutex<Codes>>,
}

fn login(name: &str) -> Value {
    let id = [HOUSE, ADA].iter().find(|(known, _)| *known == name);
    json!({"User":{"Name":name,"Id":Uuid::from_u128(id.unwrap().1)},
        "ServerId":Uuid::from_u128(SERVER),"AccessToken":name})
}

fn id((_, user): (&str, u128)) -> String {
    let (server, user) = (Uuid::from_u128(SERVER), Uuid::from_u128(user));
    format!("{server} {user}").to_uppercase()
}

fn episode(n: u128) -> Value {
    let mut episode = row(1, n, &format!("Episode {n}"), "Episode");
    (episode["SeriesId"], episode["ParentIndexNumber"]) = (hex(300).into(), 1.into());
    episode
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let codes: Arc<Mutex<Codes>> = Arc::default();
        let server = Self {
            address: format!("http://{}", listener.local_addr().unwrap()),
            codes: Arc::clone(&codes),
        };
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.unwrap();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let (mut line, mut token, mut length) = (String::new(), String::new(), 0);
                reader.read_line(&mut line).unwrap();
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if let Some(part) = header.split("Token=\"").nth(1) {
                        token = part.split('"').next().unwrap().to_owned();
                    }
                    if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:")
                    {
                        length = value.trim().parse().unwrap();
                    }
                    if header.trim().is_empty() {
                        break;
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let body = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let (status, reply) = Self::reply(&line, &token, &body, &mut codes.lock().unwrap());
                let reply = reply.to_string();
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                     Connection: close\r\n\r\n{reply}",
                    reply.len()
                );
            }
        });
        server
    }

    fn reply(line: &str, token: &str, body: &Value, codes: &mut Codes) -> (u16, Value) {
        let list = |rows: Vec<Value>| json!({"Items":rows,"TotalRecordCount":rows.len()});
        let value = |key: &str| {
            let value = line.split(&format!("{key}=")).nth(1)?;
            value.split(['&', ' ']).next().map(str::to_owned)
        };
        let reply = if line.contains("/QuickConnect/Initiate") {
            let code = format!("{:06}", codes.len() + 1);
            codes.push((code.clone(), None));
            json!({"Code":code,"Secret":code})
        } else if line.contains("/QuickConnect/Authorize") {
            let wanted = value("code").unwrap();
            match codes.iter_mut().find(|(code, _)| *code == wanted) {
                Some((_, by)) => *by = Some(token.to_owned()),
                None => return (404, json!("Error processing request.")),
            }
            json!(true)
        } else if line.contains("/QuickConnect/Connect") {
            let secret = value("secret").unwrap();
            let approved = codes
                .iter()
                .any(|(code, by)| *code == secret && by.is_some());
            json!({"Authenticated":approved})
        } else if line.contains("/Users/AuthenticateWithQuickConnect") {
            let by = codes.iter().find(|(code, _)| body["Secret"] == **code);
            login(by.unwrap().1.as_ref().unwrap())
        } else if line.contains("/Users/AuthenticateByName") {
            login(body["Username"].as_str().unwrap())
        } else if line.contains("/Users/Me") {
            login(token)["User"].clone()
        } else if line.contains("/UserViews") {
            list(vec![root(1, "Movies", "movies")])
        } else if line.contains("/Shows/") {
            list([EPISODE, EPISODE + 1].map(episode).to_vec())
        } else if line.contains(&format!("/Items/{} ", hex(EPISODE))) {
            episode(EPISODE)
        } else if line.contains("/Items") {
            list(vec![row(1, FILM, &format!("Film of {token}"), "Movie")])
        } else {
            json!({})
        };
        (200, reply)
    }

    fn client(&self, name: &str) -> Arc<Mutex<Jellyfin>> {
        let mut client = Jellyfin::default();
        let login = json!({"action":"login","server":self.address,"username":name,"password":"x"});
        assert_eq!(window(&mut client, login)["user"], name);
        let policy = json!({"action":"visibility","libraries":true,"show_adult":false,
            "private_libraries":[]});
        assert!(window(&mut client, policy)["error"].is_null());
        Arc::new(Mutex::new(client))
    }
}

/// A player of the household that Ada's phone, `CLIENT`, has brought her account to.
struct Home {
    server: Server,
    player: Player,
    asked: std::cell::Cell<u32>,
}

impl Home {
    fn new() -> Self {
        let home = Self {
            server: Server::start(),
            player: Player::start(),
            asked: std::cell::Cell::new(0),
        };
        home.player.shell.features.lock().unwrap().users = true;
        home.player.know(CLIENT);
        home.player.know(OTHER);
        home.opens(HOUSE);
        home.says(HOUSE);
        home
    }

    /// The client is signed in as this one.
    fn opens(&self, who: (&str, u128)) {
        *self.player.shell.jellyfin.lock().unwrap() = Some(self.server.client(who.0));
    }

    /// The shell names this one as the one in use.
    fn says(&self, current: (&str, u128)) {
        let user = |who: (&str, u128), phones: &[&str]| HostUser {
            id: id(who),
            name: who.0.into(),
            household: who == HOUSE,
            current: who == current,
            phones: phones.iter().map(|&phone| phone.into()).collect(),
        };
        self.player.shell.state.lock().unwrap().users =
            vec![user(HOUSE, &[]), user(ADA, &[CLIENT])];
    }

    fn ask(&self, phone: &str, method: &str, target: &str, body: &Value) -> Answer {
        self.asked.set(self.asked.get() + 1);
        let nonce = format!("a-nonce-of-the-phone-{}", self.asked.get());
        let body = if method == "GET" {
            String::new()
        } else {
            body.to_string()
        };
        let mut signed = self.player.signed(&nonce, method, target);
        signed.client = phone;
        signed.body = &body;
        self.player.send_signed(true, &signed)
    }

    fn get(&self, phone: &str, target: &str) -> Answer {
        self.ask(phone, "GET", target, &Value::Null)
    }

    fn names(&self, phone: &str) -> Vec<String> {
        let list = self.get(phone, "/v1/users").json();
        let users = list["users"].as_array().unwrap().iter();
        users
            .map(|user| user["name"].as_str().unwrap().to_owned())
            .collect()
    }
}

#[test]
fn a_phone_is_told_of_the_household_and_of_the_accounts_it_has_brought() {
    let home = Home::new();
    assert_eq!(home.names(CLIENT), ["House", "Ada"]);
    assert_eq!(home.names(OTHER), ["House"]);
    let list = home.get(OTHER, "/v1/users");
    assert_eq!(list.json()["server"], home.server.address);
    assert!(!list.json().to_string().contains("Ada"));
    let info = home.get(OTHER, "/v1/info").json();
    assert!(
        info["capabilities"]
            .as_array()
            .unwrap()
            .contains(&json!("users"))
    );

    // Not in the clear, and not on a player that has one account.
    let token = home.player.pair(THIRD);
    assert_eq!(home.player.get("/v1/users", &token).status, 404);
    home.player.shell.features.lock().unwrap().users = false;
    assert_eq!(home.get(CLIENT, "/v1/users").status, 404);
}

#[test]
fn the_library_of_somebody_is_shown_to_their_phone_only() {
    let home = Home::new();
    let movies = "/v1/browse?node=jellyfin.movies";
    assert_eq!(titles(&home.get(OTHER, movies).json()), ["Film of House"]);
    home.opens(ADA);
    home.says(ADA);
    {
        let mut state = home.player.shell.state.lock().unwrap();
        state.status = PlaybackStatus::Playing;
        state.title = Some("Film of Ada".into());
        state.item = Some(hex(FILM));
    }
    assert_eq!(titles(&home.get(CLIENT, movies).json()), ["Film of Ada"]);
    assert_eq!(
        home.get(CLIENT, "/v1/state").json()["item"]["title"],
        "Film of Ada"
    );

    let play = json!({"id":"1","item":format!("jellyfin.video.{}", hex(FILM))});
    let artwork = format!("/v1/artwork?id=jellyfin.{}", hex(FILM));
    for answer in [
        home.get(OTHER, movies),
        home.get(OTHER, "/v1/search?source=jellyfin&q=film"),
        home.get(OTHER, &artwork),
        home.ask(OTHER, "POST", "/v1/play", &play),
    ] {
        assert_eq!((answer.status, answer.code()), (503, "unavailable".into()));
    }
    assert!(home.player.shell.plays.lock().unwrap().is_empty());
    let state = home.get(OTHER, "/v1/state").json();
    assert_eq!(
        (&state["status"], &state["item"]["title"]),
        (&json!("playing"), &json!("OK Player"))
    );
    assert!(state["user"].is_null());
    assert_eq!(home.get(CLIENT, "/v1/state").json()["user"], id(ADA));
    let pause = json!({"id":"2","action":"pause"});
    let paused = home.ask(OTHER, "POST", "/v1/command", &pause);
    assert!(!paused.json().to_string().contains("Ada"));
}

/// The shell says who is there, and the client changes on a thread of its own.
#[test]
fn while_the_account_changes_nobody_sees_the_wrong_library() {
    let home = Home::new();
    home.opens(ADA);
    let movies = "/v1/browse?node=jellyfin.movies";
    assert_eq!(home.get(OTHER, movies).status, 503);
    assert_eq!(titles(&home.get(CLIENT, movies).json()), ["Film of Ada"]);
    // One that the shell does not know yet belongs to nobody.
    home.player.shell.state.lock().unwrap().users.truncate(1);
    assert_eq!(home.get(CLIENT, movies).status, 503);
}

#[test]
fn the_household_lets_a_phone_in_and_nobody_else_does() {
    let home = Home::new();
    home.server
        .codes
        .lock()
        .unwrap()
        .push(("654321".into(), None));
    let code = json!({"code":"654321"});
    for wrong in ["", "65 21", "65432a", "1&userId=2"] {
        let answer = home.ask(OTHER, "POST", "/v1/users/approve", &json!({"code":wrong}));
        assert_eq!(answer.status, 404, "{wrong}");
    }
    assert_eq!(
        home.ask(
            OTHER,
            "POST",
            "/v1/users/approve",
            &json!({"code":"111111"})
        )
        .status,
        503
    );
    let by = || home.server.codes.lock().unwrap()[0].1.clone();
    for (client, shell) in [(ADA, ADA), (ADA, HOUSE)] {
        home.opens(client);
        home.says(shell);
        assert_eq!(
            home.ask(CLIENT, "POST", "/v1/users/approve", &code).status,
            503
        );
        assert_eq!(by(), None);
    }
    home.opens(HOUSE);
    home.says(HOUSE);
    assert_eq!(
        home.ask(OTHER, "POST", "/v1/users/approve", &code).status,
        200
    );
    assert_eq!(by().as_deref(), Some("House"));
}

#[test]
fn a_phone_brings_the_account_of_its_owner_and_learns_no_secret() {
    let home = Home::new();
    let finish = || home.ask(CLIENT, "POST", "/v1/users/join/finish", &json!({}));
    assert_eq!(finish().status, 410, "nothing was begun");
    let code = home
        .ask(CLIENT, "POST", "/v1/users/join", &json!({}))
        .json()["code"]
        .clone();
    assert_eq!(
        (finish().status, finish().code()),
        (409, "not_approved".into())
    );
    // Another phone cannot take it over.
    assert_eq!(
        home.ask(OTHER, "POST", "/v1/users/join/finish", &json!({}))
            .status,
        410
    );

    // The phone approves it on the server with its own sign-in.
    let phone = home.server.client("Ada");
    let approved = window(
        &mut phone.lock().unwrap(),
        json!({"action":"approve","code":code}),
    );
    assert!(approved["error"].is_null(), "{approved}");
    let answer = finish();
    assert_eq!(answer.json(), json!({"user":{"id":id(ADA),"name":"Ada"}}));
    let joined = home.player.shell.joined.lock().unwrap().clone();
    assert_eq!(joined.len(), 1);
    assert_eq!((&*joined[0].phone, &joined[0].id), (CLIENT, &id(ADA)));
    assert!(!joined[0].credential.is_empty());
    assert_eq!(finish().status, 410);
    // The one who watches on the player was not disturbed.
    let client = home.player.shell.jellyfin.lock().unwrap().clone().unwrap();
    assert!(client.lock().unwrap().account().unwrap().id == id(HOUSE));
}

#[test]
fn a_phone_changes_to_an_account_of_its_own() {
    let home = Home::new();
    let wants =
        |phone: &str, who| home.ask(phone, "POST", "/v1/users/use", &json!({"user":id(who)}));
    let wanted = || std::mem::take(&mut *home.player.shell.wanted.lock().unwrap());
    assert_eq!(wants(OTHER, ADA).status, 404);
    assert_eq!(wants(CLIENT, HOUSE).status, 202);
    assert!(wanted().is_empty(), "that one is there");
    assert_eq!(wants(CLIENT, ADA).status, 202);
    let asked = wanted();
    assert_eq!((&*asked[0].phone, &asked[0].user), (CLIENT, &id(ADA)));

    // Her film is not ended by a phone that may not even see what it is.
    home.says(ADA);
    home.player.shell.state.lock().unwrap().status = PlaybackStatus::Playing;
    assert_eq!(wants(OTHER, HOUSE).status, 503);
    assert!(wanted().is_empty());
    assert_eq!(wants(CLIENT, HOUSE).status, 202);
    home.player.shell.state.lock().unwrap().status = PlaybackStatus::Idle;
    assert_eq!(wants(OTHER, HOUSE).status, 202);
    assert_eq!(wanted().len(), 2);
}

/// The neighbours of an episode name what somebody watches.
#[test]
fn a_phone_that_may_not_see_the_library_takes_no_step_in_it() {
    let home = Home::new();
    home.opens(ADA);
    home.says(ADA);
    home.player.shell.features.lock().unwrap().episodes = true;
    {
        let mut state = home.player.shell.state.lock().unwrap();
        state.status = PlaybackStatus::Playing;
        state.item = Some(hex(EPISODE));
    }
    let own = (0..400).find_map(|_| {
        std::thread::sleep(Duration::from_millis(5));
        let state = home.get(CLIENT, "/v1/state").json();
        (state["can"]["next"] == true).then_some(state)
    });
    assert!(own.expect("her own phone can")["episodes"]["node"].is_string());
    let strange = home.get(OTHER, "/v1/state").json();
    assert_eq!(strange["can"]["next"], false);
    assert!(strange.get("episodes").is_none(), "{strange}");
    let next = json!({"id":"n","action":"next"});
    assert_eq!(home.ask(OTHER, "POST", "/v1/command", &next).status, 503);
    let list = format!("/v1/browse?node=jellyfin.episodes.{}", hex(EPISODE));
    assert_eq!(home.get(OTHER, &list).status, 503);
    assert!(home.player.shell.plays.lock().unwrap().is_empty());
    assert_eq!(home.ask(CLIENT, "POST", "/v1/command", &next).status, 200);
    assert_eq!(home.player.shell.plays.lock().unwrap().len(), 1);
}
