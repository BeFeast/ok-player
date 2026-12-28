mod audio;
mod block_cache;
mod clip;
mod credential;
mod disc;
mod discover;
mod focus;
mod identity;
mod libraries;
mod music;
mod playlists;
mod resume;
mod saved;
mod sorting;
mod subtitles;
mod trickplay;
mod viewing;
mod visibility;

use super::*;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::{Duration, Instant};

const ID: &str = "51d0a6ed629f4ef78fbe19b4c451952b";
const LOGIN: &str = r#"{"User":{"Name":"Ada"},"AccessToken":"private-token","SessionInfo":{"Path":"private-path"}}"#;
const VISIBLE_ANCESTRY: &str =
    r#"[{"Id":"0000000000000000000000000000f00d","Name":"Library","Type":"CollectionFolder"}]"#;
const CODE: &str = r#"{"Authenticated":false,"Secret":"private-secret","Code":"123456"}"#;

/// Upper bound on one step of the fake server, so that a missing request fails
/// the test instead of hanging it. Between two requests the client writes and
/// syncs its viewing state and compares whole media blocks in a debug build,
/// which takes seconds on a busy disk or CPU, so this stays far above that.
const SERVER_WAIT: Duration = Duration::from_secs(60);

pub(crate) struct Request {
    pub(crate) line: String,
    auth: String,
    range: String,
    validator: String,
    body: Value,
}

fn read_request(mut stream: &TcpStream) -> Request {
    stream.set_read_timeout(Some(SERVER_WAIT)).unwrap();
    let mut reader = BufReader::new(&mut stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut auth = String::new();
    let mut range = String::new();
    let mut validator = String::new();
    let mut length = 0;
    for header in (&mut reader).lines() {
        let header = header.unwrap();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        match name.to_ascii_lowercase().as_str() {
            "authorization" => auth = value.trim().to_owned(),
            "range" => range = value.trim().to_owned(),
            "if-range" => validator = value.trim().to_owned(),
            "content-length" => length = value.trim().parse().unwrap(),
            _ => {}
        }
    }
    let mut bytes = vec![0; length];
    reader.read_exact(&mut bytes).unwrap();
    Request {
        line,
        auth,
        range,
        validator,
        body: if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap()
        },
    }
}

// Exercise the real client and HTTP parser against a disposable, loopback-only
// origin. Bound accept waits so a missing request cannot hang a test run.
fn serve(replies: Vec<(u16, Vec<u8>)>) -> (String, thread::JoinHandle<Vec<Request>>) {
    serve_with_headers(
        replies
            .into_iter()
            .map(|(status, body)| (status, body, ""))
            .collect(),
    )
}

fn serve_with_headers(
    replies: Vec<(u16, Vec<u8>, &'static str)>,
) -> (String, thread::JoinHandle<Vec<Request>>) {
    serve_with_hook(replies, |_| {})
}

pub(crate) fn serve_with_hook(
    replies: Vec<(u16, Vec<u8>, &'static str)>,
    before_response: impl FnMut(&Request) + Send + 'static,
) -> (String, thread::JoinHandle<Vec<Request>>) {
    serve_with_writer(replies, before_response, |stream, body| {
        stream.write_all(body).unwrap()
    })
}

fn serve_with_writer(
    replies: Vec<(u16, Vec<u8>, &'static str)>,
    mut before_response: impl FnMut(&Request) + Send + 'static,
    mut write_body: impl FnMut(&mut TcpStream, &[u8]) + Send + 'static,
) -> (String, thread::JoinHandle<Vec<Request>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}/jf/", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let accept = || {
            let deadline = Instant::now() + SERVER_WAIT;
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(e)
                        if e.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(e) => panic!("expected another HTTP request: {e}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let request = read_request(&stream);
            (stream, request)
        };
        // After a refusal the client asks for the account, once for each. That is answered here, and
        // is not among the replies or the requests.
        let mut saved_lookup = false;
        let mut questions = 0;
        let mut asked_again = None;
        let mut account = (200, String::new());
        let mut user = json!({"Id":Uuid::from_u128(33),"Name":"Ada"});
        let answer = |mut stream: TcpStream, (status, body): &(u16, String)| {
            let length = body.len();
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n{body}").unwrap();
        };
        for (status, body, headers) in replies {
            let (mut stream, request) = loop {
                let (stream, request) = accept();
                // Saved queues ask for folder permissions independently of
                // the scripted media responses. Tests may supply their own policy.
                if saved_lookup
                    && request.line.contains("/Users/Me ")
                    && !body.windows(8).any(|part| part == br#""Policy""#)
                {
                    let mut viewer = user.clone();
                    viewer["Policy"] = json!({"EnableAllFolders":true});
                    answer(stream, &(200, viewer.to_string()));
                    saved_lookup = false;
                    continue;
                }
                // Shelves and searches can ask what is above what they found. If a test has
                // scripted the next JSON object, answer this extra request with a plain library.
                if request.line.contains("/Ancestors") && status == 200 && body.starts_with(b"{") {
                    answer(stream, &(200, VISIBLE_ANCESTRY.to_owned()));
                    continue;
                }
                if questions == 0 || !request.line.contains("/Users/Me ") {
                    break (stream, request);
                }
                answer(stream, &account);
                questions -= 1;
            };
            if request.line.contains("/Users/AuthenticateByName")
                && let Ok(login) = serde_json::from_slice::<Value>(&body)
                && login["User"]["Id"].is_string()
            {
                user = login["User"].clone();
            }
            // A folder that was refused with 403 is asked for once more, and then nothing else is.
            let repeats = asked_again.take() == Some(request.line.clone());
            if matches!(status, 401 | 403) && request.line.contains("parentId=") && !repeats {
                asked_again = (status == 403).then(|| request.line.clone());
                questions += 1;
                account = match (status, body.as_slice()) {
                    (_, OUT_OF_HOURS) => (403, String::new()),
                    (_, THEN_AWAY) => (503, String::new()),
                    (_, THEN_ANOTHER) => (200, json!({"Id":Uuid::from_u128(99)}).to_string()),
                    (401, NOT_PERMITTED) | (403, _) => (200, user.to_string()),
                    _ => (401, String::new()),
                };
            }
            saved_lookup = request.line.contains("fields=MediaSources")
                && request.line.contains("ids=")
                || saved_lookup && request.line.contains("/Ancestors");
            before_response(&request);
            requests.push(request);
            let location = if status == 307 {
                "Location: /elsewhere\r\n"
            } else {
                ""
            };
            write!(stream, "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{location}{headers}Connection: close\r\n\r\n",body.len()).unwrap();
            write_body(&mut stream, &body);
        }
        for _ in 0..questions {
            let (stream, request) = accept();
            assert!(request.line.contains("/Users/Me "), "{}", request.line);
            answer(stream, &account);
        }
        requests
    });
    (address, handle)
}

/// An origin whose replies depend on the route, allowing requests in any order.
fn serve_routed(
    answer: impl Fn(&str) -> (u16, Vec<u8>) + Send + 'static,
) -> (String, thread::JoinHandle<Vec<String>>) {
    serve_routed_with_headers(move |path| {
        let (status, data) = answer(path);
        (status, data, "")
    })
}

fn serve_routed_with_headers(
    answer: impl Fn(&str) -> (u16, Vec<u8>, &'static str) + Send + 'static,
) -> (String, thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let handle = thread::spawn(move || {
        let mut calls = Vec::new();
        loop {
            let deadline = Instant::now() + SERVER_WAIT;
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        thread::sleep(Duration::from_millis(2))
                    }
                    Err(error) => panic!("waiting for a fixture request: {error}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            let request = read_request(&stream);
            let path = request.line.split_whitespace().nth(1).unwrap();
            calls.push(path.to_owned());
            let (status, data, headers) = match path {
                "/Users/AuthenticateByName" => (
                    200,
                    json!({
                        "User":{"Name":"Viewer","Id":Uuid::from_u128(21)},
                        "ServerId":Uuid::from_u128(22),"AccessToken":"private-token"
                    })
                    .to_string()
                    .into_bytes(),
                    "",
                ),
                "/Sessions/Logout" => (204, Vec::new(), ""),
                _ => answer(path),
            };
            // A caller with a shorter deadline can leave before the reply.
            let _ = write!(
                stream,
                "HTTP/1.1 {status} Test\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                data.len()
            ).and_then(|()| stream.write_all(&data));
            if status == 204 && path == "/Sessions/Logout" {
                return calls;
            }
        }
    });
    (address, handle)
}

/// What a server answers for a folder that it closes to the account, with 401.
pub(crate) const NOT_PERMITTED: &[u8] = br#""Ada is not permitted to access Library Screen.""#;
/// The body of a 403 that the account gets for everything. A real one has none.
pub(crate) const OUT_OF_HOURS: &[u8] = b"outside the access schedule";
/// The body of a refusal after which the server fails.
const THEN_AWAY: &[u8] = b"and then it is away";
/// The body of a refusal after which the sign-in is that of somebody else.
const THEN_ANOTHER: &[u8] = b"and then it is somebody else";

fn refusal() -> (u16, Vec<u8>) {
    (401, NOT_PERMITTED.to_vec())
}

fn body(text: &str) -> (u16, Vec<u8>) {
    (200, text.as_bytes().to_vec())
}

fn request(client: &mut Jellyfin, payload: Value) -> Value {
    client.request(payload.to_string().as_bytes())
}

fn login(client: &mut Jellyfin, server: &str) -> Value {
    request(
        client,
        json!({"action":"login","server":server,"username":"Ada","password":"a secret"}),
    )
}

fn assert_pairing(reply: &Value, server: &str, digits: &str) -> String {
    let url = reply["quickConnectURL"].as_str().unwrap();
    let (document, route) = url.split_once('#').unwrap();
    let base = server.trim_end_matches('/');
    let nonce = document
        .strip_prefix(&format!("{base}/web/index.html?okp="))
        .unwrap();
    assert_eq!(Uuid::parse_str(nonce).unwrap().get_version_num(), 4);
    assert_eq!(route, format!("/quickconnect?code={digits}"));
    assert_eq!(*reply, json!({"code":digits, "quickConnectURL":url}));
    document.to_owned()
}

#[test]
fn quick_connect_uses_the_validated_web_origin_and_a_numeric_fragment() {
    for (input, expected) in [
        ("media.example.org", "https://media.example.org"),
        (
            "https://media.example.org:8920/a/b/",
            "https://media.example.org:8920/a/b",
        ),
        ("http://[::1]:8096", "http://[::1]:8096"),
    ] {
        let server = Server::new(input).unwrap();
        let code = PairingCode::new(&server, "012345").unwrap();
        assert_pairing(&code.reply(), expected, "012345");
        for bad in [
            "",
            "123",
            "1234567890123",
            "12345&userId=7",
            "00%236",
            "12 345",
            "１２３４",
        ] {
            assert!(PairingCode::new(&server, bad).is_err());
        }
    }
}

#[test]
fn quick_connect_links_follow_the_current_code_and_only_the_selected_server() {
    let (address, requests) = serve(vec![
        body(
            r#"{"Secret":"hidden","Code":"012345","ServerAddress":"https://other.invalid","AccessToken":"private-token"}"#,
        ),
        body(r#"{"Authenticated":false}"#),
        body(r#"{"Authenticated":false,"Code":"000932"}"#),
        body(r#"{"Authenticated":false,"Code":"000932"}"#),
        body(r#"{"Authenticated":false,"Code":"12345&x"}"#),
        body(r#"{"Secret":"new","Code":"000932"}"#),
    ]);
    let mut client = Jellyfin::default();
    let connect = json!({"action":"connect","server":address});
    let first = request(&mut client, connect.clone());
    let poll = json!({"action":"poll"});
    assert_eq!(request(&mut client, poll.clone()), first);
    let next = request(&mut client, poll.clone());
    assert_eq!(request(&mut client, poll.clone()), next);
    let malformed = request(&mut client, poll.clone());
    assert_eq!(
        request(&mut client, poll.clone())["error"],
        Failure::InvalidRequest.message()
    );
    let fresh = request(&mut client, connect);
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    assert!(request(&mut client, poll).get("quickConnectURL").is_none());
    assert_eq!(requests.join().unwrap().len(), 6);

    let first_page = assert_pairing(&first, &address, "012345");
    let next_page = assert_pairing(&next, &address, "000932");
    assert_ne!(first_page, next_page);
    assert_ne!(next_page, assert_pairing(&fresh, &address, "000932"));
    assert!(malformed.get("error").is_some());
    assert!(malformed.get("quickConnectURL").is_none());
}

#[test]
fn quick_connect_preserves_device_identity_and_projects_only_catalogue_fields() {
    let episode = json!({"Items":[
        {"Name":"Arrival","Id":ID,"Type":"Episode","IndexNumber":3,"ParentIndexNumber":1,
        "SeriesName":"Space","Overview":"First contact","ProductionYear":2026,
        "RunTimeTicks":1_000_000_000,"UserData":{"PlaybackPositionTicks":250_000_000},
        "ImageTags":{"Primary":"private-tag"},"Path":"private-path"},
        {"Name":"ignore","Id":"../../invalid","Type":"Movie"}
    ]});
    let (server, requests) = serve(vec![
        body(CODE),
        body(CODE),
        body(r#"{"Authenticated":true}"#),
        body(LOGIN),
        body(&json!({"Id":Uuid::from_u128(33)}).to_string()),
        body(&episode.to_string()),
        body(VISIBLE_ANCESTRY),
        (204, vec![]),
    ]);
    let mut client = Jellyfin::default();
    let code = request(&mut client, json!({"action":"connect","server":server}));
    assert_pairing(&code, &server, "123456");
    assert_eq!(request(&mut client, json!({"action":"poll"})), code);
    assert_eq!(
        request(&mut client, json!({"action":"poll"})),
        json!({"user":"Ada"})
    );
    assert_eq!(
        request(&mut client, json!({"action":"resume"})),
        json!({"items":[{
            "title":"Arrival","id":ID,"kind":"Episode","season":1,"episode":3,"year":2026,
            "series":"Space","overview":"First contact","duration":100.0,"position":25.0,"progress":0.25,"artwork":true
        }]})
    );
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    assert_eq!(
        request(&mut client, json!({"action":"recent"}))["expired"],
        true
    );

    let requests = requests.join().unwrap();
    assert!(
        requests[0]
            .line
            .starts_with("POST /jf/QuickConnect/Initiate ")
    );
    assert!(
        requests[0]
            .auth
            .starts_with("MediaBrowser Client=\"OK Player\", Device=\"Desktop\", DeviceId=\"")
    );
    assert!(!requests[0].auth.contains("Token="));
    for req in &requests[1..=2] {
        assert!(
            req.line
                .starts_with("GET /jf/QuickConnect/Connect?secret=private-secret ")
        );
        assert_eq!(req.auth, requests[0].auth);
    }
    assert!(
        requests[3]
            .line
            .starts_with("POST /jf/Users/AuthenticateWithQuickConnect ")
    );
    assert_eq!(requests[3].body, json!({"Secret":"private-secret"}));
    assert!(requests[4].line.starts_with("GET /jf/Users/Me "));
    assert!(requests[5].line.starts_with("GET /jf/UserItems/Resume?"));
    assert!(requests[5].line.contains("mediaTypes=Video"));
    assert!(requests[7].line.starts_with("POST /jf/Sessions/Logout "));
    for req in &requests[4..] {
        assert_eq!(
            req.auth,
            format!("{}, Token=\"private-token\"", requests[0].auth)
        );
        assert!(!req.line.contains("private-token"));
    }
}

#[test]
fn password_login_recent_and_encoded_search_then_revocation() {
    let (server, requests) = serve(vec![
        body(LOGIN),
        body(r#"{"Items":[]}"#),
        body(r#"{"Items":[]}"#),
        (401, b"private-token".to_vec()),
    ]);
    let mut client = Jellyfin::default();
    assert_eq!(login(&mut client, &server), json!({"user":"Ada"}));
    assert_eq!(
        request(&mut client, json!({"action":"recent"})),
        json!({"items":[]})
    );
    assert_eq!(
        request(
            &mut client,
            json!({"action":"search","query":"  кино & tag=xyz  "})
        ),
        json!({"items":[]})
    );
    let expired = request(&mut client, json!({"action":"resume"}));
    assert_eq!(expired["expired"], true);
    assert!(!expired.to_string().contains("private-token"));
    assert_eq!(request(&mut client, json!({"action":"recent"})), expired);
    let requests = requests.join().unwrap();
    assert!(
        requests[0]
            .line
            .starts_with("POST /jf/Users/AuthenticateByName ")
    );
    assert_eq!(requests[0].body, json!({"Username":"Ada","Pw":"a secret"}));
    assert!(requests[1].line.starts_with("GET /jf/Items?"));
    assert!(requests[1].line.contains("sortBy=DateCreated"));
    assert!(requests[1].line.contains("sortOrder=Descending"));
    assert!(requests[2].line.contains("searchTerm="));
    assert!(requests[2].line.contains("%26"));
    assert!(!requests[2].line.contains("&tag="));
    assert!(
        requests
            .iter()
            .all(|r| !r.line.contains("private-token") && !r.line.contains("a secret"))
    );
}

#[test]
fn quick_connect_survives_a_transient_poll_failure_without_reposting_credentials() {
    let (address, requests) = serve(vec![
        body(CODE),
        (503, vec![]),
        body(r#"{"Authenticated":true}"#),
        body(LOGIN),
        body(&json!({"Id":Uuid::from_u128(33)}).to_string()),
    ]);
    let mut client = Jellyfin::default();
    let code = request(&mut client, json!({"action":"connect","server":address}));
    assert_pairing(&code, &address, "123456");
    assert_eq!(request(&mut client, json!({"action":"poll"})), code);
    assert_eq!(
        request(&mut client, json!({"action":"poll"})),
        json!({"user":"Ada"})
    );
    let requests = requests.join().unwrap();
    assert_eq!(requests[1].line, requests[2].line);
    assert!(requests[1].line.starts_with("GET "));
}

#[test]
fn failed_quick_connect_stops_after_a_bounded_retry_and_does_not_blame_tls_on_http() {
    let (address, requests) = serve(vec![
        (503, vec![]),
        body(CODE),
        (503, vec![]),
        (503, vec![]),
        (503, vec![]),
    ]);
    let mut client = Jellyfin::default();
    let connect = json!({"action":"connect","server":address});
    let failed = request(&mut client, connect.clone());
    let message = failed["error"].as_str().unwrap();
    assert!(message.contains("Quick Connect") && !message.contains("TLS"));
    let code = request(&mut client, connect);
    for _ in 0..2 {
        assert_eq!(request(&mut client, json!({"action":"poll"})), code);
    }
    let failed = request(&mut client, json!({"action":"poll"}));
    assert!(failed["error"].as_str().unwrap().contains("Quick Connect"));
    assert_eq!(
        request(&mut client, json!({"action":"poll"}))["error"],
        Failure::InvalidRequest.message()
    );
    assert_eq!(requests.join().unwrap().len(), 5);
}

#[test]
fn invalid_credentials_expired_code_and_redirects_return_safe_errors() {
    let (address, requests) = serve(vec![
        (401, b"a secret".to_vec()),
        body(CODE),
        (404, b"private-secret".to_vec()),
        (307, vec![]),
    ]);
    let mut client = Jellyfin::default();
    let failed = login(&mut client, &address);
    assert_eq!(failed["expired"], false);
    assert!(!failed.to_string().contains("a secret"));
    assert_eq!(
        request(&mut client, json!({"action":"connect","server":address}))["code"],
        "123456"
    );
    let expired = request(&mut client, json!({"action":"poll"}));
    assert_eq!(expired["expired"], true);
    assert!(!expired.to_string().contains("private-secret"));
    let redirect = login(&mut client, &address);
    assert!(redirect["error"].as_str().unwrap().contains("Redirects"));
    assert_eq!(requests.join().unwrap().len(), 4);
}

#[test]
fn artwork_validates_ids_and_decoded_size_and_degrades_independently() {
    let mut poster = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut poster)
        .encode_image(&image::RgbImage::new(4, 6))
        .unwrap();
    let mut too_wide = Vec::new();
    image::codecs::jpeg::JpegEncoder::new(&mut too_wide)
        .encode_image(&image::RgbImage::new(1025, 1))
        .unwrap();
    let (address, requests) = serve(vec![
        body(LOGIN),
        (200, poster.clone()),
        (200, too_wide),
        (404, vec![]),
        (200, poster.clone()),
    ]);
    let mut client = Jellyfin::default();
    assert_eq!(login(&mut client, &address)["user"], "Ada");
    let invalid = request(
        &mut client,
        json!({"action":"artwork","id":"../../other-server"}),
    );
    assert!(invalid["error"].is_string());
    let first = request(&mut client, json!({"action":"artwork","id":ID}));
    assert_eq!(first["image"], STANDARD.encode(&poster));
    assert!(request(&mut client, json!({"action":"artwork","id":ID}))["error"].is_string());
    let batch = request(
        &mut client,
        json!({"action":"artworks","ids":[ID,Uuid::new_v4().to_string()]}),
    );
    let images = batch["images"].as_object().unwrap();
    assert_eq!(images.len(), 1);
    assert_eq!(
        images.values().next().unwrap().as_str(),
        first["image"].as_str()
    );
    let requests = requests.join().unwrap();
    assert!(
        requests[1]
            .line
            .starts_with(&format!("GET /jf/Items/{ID}/Images/Primary?"))
    );
    assert!(requests[1].line.contains("format=Jpg"));
    assert!(requests[1].line.contains("maxWidth=380"));
    assert!(requests[1].line.contains("maxHeight=570"));
}

#[test]
fn reject_ambiguous_origins_and_keep_percentage_bounded() {
    for origin in [
        "https://user:password@example.org",
        "http://example.org",
        "http://localhost.example.org",
        "https://example.org:65536",
        "https://example.org/?api_key=secret",
        "https://example.org/#fragment",
        "https://example.org/a/../b",
        "https://example.org/%2e%2e",
        "ftp://example.org",
        "/relative",
        "",
    ] {
        assert!(Server::new(origin).is_err(), "accepted {origin}");
    }
    for origin in [
        "https://example.org:8443/jellyfin",
        "http://[::1]:8096",
        "http://localhost",
    ] {
        assert!(
            Server::new(origin).is_ok(),
            "unexpectedly rejected {origin}"
        );
    }
    let row = json!({"Id":ID,"Name":"Film","Type":"Movie","IndexNumber":23,"UserData":{"PlayedPercentage":120}});
    let projected = item(&row).unwrap();
    assert_eq!(projected["progress"], 1.0);
    assert_eq!(projected["duration"], 0.0);
    assert_eq!(projected["artwork"], false);
    assert!(projected.get("episode").is_none());
}

#[test]
fn lan_http_requires_quick_connect_opt_in_and_a_literal_private_ipv4_address() {
    // Construct clients only. No DNS, connection or server request is needed.
    for octets in [
        [10, 0, 0, 1],
        [172, 16, 0, 1],
        [172, 31, 255, 254],
        [192, 168, 0, 1],
    ] {
        let host = std::net::Ipv4Addr::from(octets);
        let address = format!("http://{host}:8096/jellyfin");
        let server = Server::for_pairing(&address, true).unwrap();
        let code = PairingCode::new(&server, "012345").unwrap();
        assert_pairing(&code.reply(), &address, "012345");
        assert!(Server::for_pairing(&address, false).is_err());
        assert!(Server::new(&address).is_err());
        for invalid in [
            format!("http://{host}.example.org"),
            format!("http://user@{host}"),
            format!("http://0{host}"),
            format!("http://{host}?token=secret"),
            format!("http://{host}:99999"),
        ] {
            assert!(Server::for_pairing(&invalid, true).is_err());
        }
        assert!(
            serde_json::from_value::<Action>(json!({
                "action":"login", "server":address, "username":"Ada", "password":"sample",
                "allow_lan_http":true
            }))
            .is_err()
        );
    }
    for address in [
        "http://media.example.org",
        "http://192.0.2.1",
        "http://172.15.0.1",
        "http://172.32.0.1",
        "http://169.254.1.1",
        "http://[fd00::1]",
        "http://0.0.0.0",
    ] {
        assert!(
            Server::for_pairing(address, true).is_err(),
            "accepted {address}"
        );
    }
    assert!(matches!(
        serde_json::from_value::<Action>(
            json!({"action":"connect", "server":"https://example.org"})
        ),
        Ok(Action::Connect {
            allow_lan_http: false,
            ..
        })
    ));
    assert!(matches!(
        serde_json::from_value::<Action>(
            json!({"action":"connect", "server":"http://example.org", "allow_lan_http":true})
        ),
        Ok(Action::Connect {
            allow_lan_http: true,
            ..
        })
    ));
}

const PROBE: &str = "Content-Range: bytes 0-0/2097155\r\nETag: \"one\"\r\n";

fn item_page() -> Vec<u8> {
    json!({"Items":[{"Id":ID,"Name":"A Night at Sea","Type":"Movie"}]})
        .to_string()
        .into_bytes()
}

fn playback_info(id: &str) -> Vec<u8> {
    json!({"MediaSources":[{
        "Id":id, "Protocol":"File","SupportsDirectPlay":true, "Container":"mkv",
        "Path":"secret-path", "TranscodingUrl":"https://different.example.org/private-token",
        "RequiredHttpHeaders":{"Authorization":"server-chosen"}
    }]})
    .to_string()
    .into_bytes()
}

fn signed_in(server: &str) -> Jellyfin {
    let mut client = Jellyfin::default();
    assert_eq!(login(&mut client, server), json!({"user":"Ada"}));
    let page = request(&mut client, json!({"action":"resume"}));
    assert_eq!(page["items"][0]["id"], ID);
    client
}

#[test]
fn direct_play_is_local_one_shot_seekable_and_stops_at_logout() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info("edition1"), ""),
        (206, vec![7], PROBE),
        (
            206,
            vec![7; 1_048_576],
            "Content-Range: bytes 0-1048575/2097155\r\nETag: \"one\"\r\n",
        ),
        (
            206,
            vec![3, 4, 5],
            "Content-Range: bytes 2097152-2097154/2097155\r\nETag: \"one\"\r\n",
        ),
        (204, vec![], ""),
    ]);
    let mut client = signed_in(&address);
    let result = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(result["canResume"], true);
    let uri = result["stream"].as_str().unwrap();
    assert!(uri.starts_with("okpjellyfin://"));
    for private in [
        "secret-path",
        "edition1",
        "private-token",
        ID,
        address.as_str(),
    ] {
        assert!(!result.to_string().contains(private));
    }
    assert_eq!(direct_play_title(uri).as_deref(), Some("A Night at Sea"));
    let mut reader = DirectStream::open(uri).unwrap();
    assert!(DirectStream::open(uri).is_none());
    assert_eq!(reader.size(), 2_097_155);
    assert!(reader.seek_to(0));
    assert_eq!(reader.read_chunk(2).unwrap(), [7, 7]);
    assert!(reader.seek_to(902));
    assert_eq!(reader.read_chunk(1).unwrap(), [7]);
    let mut offset = 903;
    while offset < 1_048_576 {
        let chunk = reader.read_chunk(1_048_576).unwrap();
        assert!(!chunk.is_empty());
        offset += chunk.len();
    }
    assert!(!reader.seek_to(-1));
    assert!(!reader.seek_to(2_097_156));
    assert!(reader.seek_to(2_097_152));
    assert_eq!(reader.read_chunk(4).unwrap(), [3, 4, 5]);
    assert!(reader.read_chunk(1).unwrap().is_empty());
    assert!(reader.seek_to(2_097_154));
    assert_eq!(request(&mut client, json!({"action":"logout"})), json!({}));
    assert!(
        reader.read_chunk(1).is_err(),
        "even the previous block must be inaccessible"
    );
    let calls = calls.join().unwrap();
    assert!(
        calls[2]
            .line
            .starts_with(&format!("GET /jf/Items/{ID}/PlaybackInfo"))
    );
    assert_eq!(calls[3].range, "bytes=0-0");
    assert_eq!(calls[4].range, "bytes=0-1048575");
    assert_eq!(calls[5].range, "bytes=2097152-2097154");
    assert_eq!(calls[5].validator, "\"one\"");
    for call in &calls[3..=5] {
        assert!(
            call.line
                .starts_with(&format!("GET /jf/Videos/{ID}/stream?"))
        );
        assert!(call.line.contains("static=true"));
        assert!(call.line.contains("mediaSourceId=edition1"));
        assert!(call.auth.contains("private-token"));
        assert!(!call.line.contains("private-token"));
    }
}

#[test]
fn editions_require_a_choice_and_never_inherit_another_editions_position() {
    let info = json!({"MediaSources":[
        {"Id":"A","Container":"mp4","Protocol":"File","SupportsDirectPlay":true,
         "RunTimeTicks":36_010_000_000_u64,"MediaStreams":[{"Type":"Video","Height":1080}]},
        {"Id":"B","Container":"mkv","Protocol":"File","SupportsDirectPlay":true,
         "Path":"private-path","Size":6_500_000_000_u64},
        {"Id":"C","Container":"mkv","Protocol":"Http","SupportsDirectPlay":true},
        {"Id":"D","Container":"mkv","Protocol":"File","SupportsDirectPlay":false},
        {"Id":"E","Container":"mp4","Protocol":"File","SupportsDirectPlay":true,"RequiresOpening":true},
    ]}).to_string().into_bytes();
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, info.clone(), ""),
        (200, info.clone(), ""),
        (200, info, ""),
        (206, vec![7], PROBE),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"play","id":ID}));
    assert_eq!(
        reply,
        json!({"versions":[
            {"id":"A","label":"MP4 · 1080p · 1:00:01"},
            {"id":"B","label":"MKV · 6.50 GB"},
        ]})
    );
    let stale = request(&mut client, json!({"action":"play","id":ID,"version":"C"}));
    assert!(stale["error"].is_string());
    let result = request(&mut client, json!({"action":"play","id":ID,"version":"B"}));
    assert_eq!(result["canResume"], false);
    drop(client);
    assert!(DirectStream::open(result["stream"].as_str().unwrap()).is_none());
    assert!(
        calls
            .join()
            .unwrap()
            .last()
            .unwrap()
            .line
            .contains("mediaSourceId=B")
    );
}

#[test]
fn direct_play_rejects_url_substitution_redirects_and_bad_or_truncated_ranges() {
    let mut replies = vec![(200, LOGIN.as_bytes().to_vec(), ""), (200, item_page(), "")];
    for bad in [
        (307, vec![], ""),
        (200, vec![7], PROBE),
        (206, vec![7], "Content-Range: bytes 1-1/1234\r\n"),
        (206, vec![], PROBE),
        (206, vec![7, 8], PROBE),
        (206, vec![7], "Content-Range: bytes 0-0/*\r\n"),
    ] {
        replies.push((200, playback_info("v"), ""));
        replies.push(bad);
    }
    let (address, calls) = serve_with_headers(replies);
    let mut client = signed_in(&address);
    for id in [
        "../other",
        "https://different.example.org",
        "66d0a6ed629f4ef78fbe19b4c451952b",
    ] {
        let rejected = request(&mut client, json!({"action":"play","id":id}));
        assert!(rejected["error"].is_string());
    }
    for _ in 0..6 {
        let failed = request(&mut client, json!({"action":"play","id":ID}));
        assert!(failed["error"].is_string());
        assert!(failed["stream"].is_null());
    }
    assert_eq!(calls.join().unwrap().len(), 14);
}

#[test]
fn direct_play_refuses_a_file_changed_during_playback() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, playback_info("x"), ""),
        (206, vec![7], PROBE),
        (
            206,
            vec![3],
            "Content-Range: bytes 2097154-2097154/2097155\r\nETag: \"two\"\r\n",
        ),
        (
            206,
            vec![3],
            "Content-Range: bytes 2097154-2097154/2097156\r\n",
        ),
    ]);
    let mut client = signed_in(&address);
    let result = request(&mut client, json!({"action":"play","id":ID}));
    let mut reader = DirectStream::open(result["stream"].as_str().unwrap()).unwrap();
    assert!(reader.seek_to(2_097_154));
    assert!(reader.read_chunk(1).is_err());
    assert!(reader.read_chunk(1).is_err());
    calls.join().unwrap();
}

#[test]
fn movie_pages_are_ordered_bounded_and_replace_direct_play_rights() {
    let page = |start: u32, count: u32| {
        let rows: Vec<_> = (start..start + count)
            .map(|i| json!({"Name":format!("Film {i}"),"Id":format!("{i:032x}"),"Type":"Movie"}))
            .collect();
        body(&json!({"Items":rows,"TotalRecordCount":74,"StartIndex":start}).to_string())
    };
    let (address, calls) = serve(vec![
        body(LOGIN),
        page(0, 36),
        page(36, 36),
        page(72, 2),
        page(36, 36),
        body(r#"{"Items":[],"TotalRecordCount":0}"#),
    ]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    for bad in [-36_i64, 2, 4_294_967_292] {
        let err = request(&mut client, json!({"action":"movies","offset":bad}));
        assert!(err["error"].is_string());
    }
    let first = request(&mut client, json!({"action":"movies"}));
    assert_eq!(first["items"].as_array().unwrap().len(), 36);
    assert_eq!(
        first["page"],
        json!({"offset":0,"first":1,"last":36,"total":74,"previous":null,"next":36})
    );
    let next = request(&mut client, json!({"action":"movies","offset":36}));
    assert_eq!(
        next["page"],
        json!({"offset":36,"first":37,"last":72,"total":74,"previous":0,"next":72})
    );
    let stale = request(
        &mut client,
        json!({"action":"play","id":first["items"][0]["id"]}),
    );
    assert!(stale["error"].is_string());
    let end = request(&mut client, json!({"action":"movies","offset":72}));
    assert_eq!(
        end["page"],
        json!({"offset":72,"first":73,"last":74,"total":74,"previous":36,"next":null})
    );
    assert_eq!(end["items"][1]["title"], "Film 73");
    assert_eq!(
        request(&mut client, json!({"action":"movies","offset":36})),
        next
    );
    let empty = request(&mut client, json!({"action":"movies","offset":0}));
    assert_eq!(
        empty["page"],
        json!({"offset":0,"first":0,"last":0,"total":0,"previous":null,"next":null})
    );
    let calls = calls.join().unwrap();
    for (call, offset) in calls[1..].iter().zip([0, 36, 72, 36, 0]) {
        assert!(call.line.starts_with("GET /jf/Items?"));
        for field in [
            "includeItemTypes=Movie&",
            "recursive=true",
            "collapseBoxSetItems=false",
            "sortBy=SortName",
            "sortOrder=Ascending",
            "limit=36",
            "enableTotalRecordCount=true",
        ] {
            assert!(call.line.contains(field), "missing {field}");
        }
        assert!(call.line.contains(&format!("startIndex={offset}&")));
    }
}

#[test]
fn movie_and_video_shelves_never_offer_collections_for_playback() {
    let rows = json!({"TotalRecordCount":4,"Items":[
        {"Name":"Box","Id":Uuid::new_v4(),"Type":"BoxSet"},
        {"Name":"Series","Id":Uuid::new_v4(),"Type":"Series"},
        {"Name":"Episode","Id":Uuid::new_v4(),"Type":"Episode"},
        {"Name":"Film","Id":ID,"Type":"Movie"}
    ]})
    .to_string();
    let (address, calls) = serve(vec![body(LOGIN), body(&rows), body(&rows), body(&rows)]);
    let mut client = Jellyfin::default();
    login(&mut client, &address);
    for action in [
        json!({"action":"recent"}),
        json!({"action":"search","query":"a"}),
    ] {
        let result = request(&mut client, action);
        assert_eq!(result["items"].as_array().unwrap().len(), 2);
        assert_eq!(result["items"][0]["kind"], "Episode");
        assert_eq!(result["items"][1]["kind"], "Movie");
    }
    let result = request(&mut client, json!({"action":"movies"}));
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(result["items"][0]["id"], ID);
    for call in &calls.join().unwrap()[1..] {
        assert!(call.line.contains("collapseBoxSetItems=false"));
    }
}

#[test]
fn ffmpeg_container_aliases_play_only_finite_supported_originals() {
    let mut replies = vec![(200, LOGIN.as_bytes().to_vec(), ""), (200, item_page(), "")];
    let cases = [
        ("mov,mp4,m4a,3gp,3g2,mj2", "File", true, Some("mp4")),
        ("Matroska, WEBM", "File", true, Some("mkv")),
        ("mov", "File", true, Some("mov")),
        ("mpegts", "File", true, Some("ts")),
        ("mov,mp4,m4a,3gp,3g2,mj2", "File", false, None),
        ("mov,mp4,m4a,3gp,3g2,mj2", "Http", true, None),
        ("mp4,../../malicious", "File", true, None),
        ("unknown,mp4", "File", true, None),
        ("m3u8,hls", "File", true, None),
    ];
    for (container, protocol, direct, expected) in cases {
        let info = json!({"MediaSources":[{
            "Id":"safe","Container":container,"Protocol":protocol,"SupportsDirectPlay":direct
        }]});
        replies.push((200, info.to_string().into_bytes(), ""));
        if expected.is_some() {
            replies.push((206, vec![7], PROBE));
        }
    }
    let (address, calls) = serve_with_headers(replies);
    let mut client = signed_in(&address);
    for (container, _, _, expected) in cases {
        let reply = request(&mut client, json!({"action":"play","id":ID}));
        if let Some(extension) = expected {
            assert_eq!(reply["canResume"], true, "{container}: {reply}");
            assert!(
                reply["stream"]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("/Jellyfin.{extension}"))
            );
        } else {
            assert!(reply["error"].is_string(), "{container}");
        }
    }
    assert_eq!(
        calls
            .join()
            .unwrap()
            .iter()
            .filter(|r| r.range == "bytes=0-0")
            .count(),
        4
    );
}

/// Without a folder in the question, 403 is about the account and not about a title.
#[test]
fn a_list_of_titles_outside_the_hours_of_the_account_closes_nothing() {
    let (address, calls) = serve_with_headers(vec![
        (200, LOGIN.as_bytes().to_vec(), ""),
        (200, item_page(), ""),
        (200, VISIBLE_ANCESTRY.as_bytes().to_vec(), ""),
        (403, vec![], ""),
    ]);
    let mut client = signed_in(&address);
    let reply = request(&mut client, json!({"action":"movies","browse":true}));
    assert_eq!(reply["error"], Failure::AccountClosed.message(), "{reply}");
    assert!(reply["accessDenied"].is_null() && reply["expired"] == false);
    assert!(client.catalogue.title(ID).is_ok());
    assert_eq!(calls.join().unwrap().len(), 4, "and nothing else is asked");
}

/// A real server gives the bytes of a film to anybody who knows its id, also when the library is
/// closed to the account. What it says of its files comes first, whatever is to be opened.
#[test]
fn no_stream_is_asked_for_before_the_server_says_that_the_title_is_there() {
    for ask in [
        json!({"action":"play","id":ID}),
        json!({"action":"play","id":ID,"version":"edition1"}),
        json!({"action":"details","id":ID}),
        json!({"action":"enqueue","id":ID}),
        json!({"action":"tvplay","id":ID}),
    ] {
        for (status, message) in [
            (404, Failure::NotListed.message()),
            (403, Failure::AccountClosed.message()),
            (500, Failure::Unavailable.message()),
        ] {
            let (address, calls) = serve_with_headers(vec![
                (200, LOGIN.as_bytes().to_vec(), ""),
                (200, item_page(), ""),
                (200, VISIBLE_ANCESTRY.as_bytes().to_vec(), ""),
                (status, vec![], ""),
            ]);
            let mut client = signed_in(&address);
            // Anything more would find nobody there, and say so.
            let reply = request(&mut client, ask.clone());
            assert_eq!(reply["error"], message, "{ask}");
            assert_eq!(reply["expired"], false, "{ask}");
            assert!(
                client.catalogue.title(ID).is_ok(),
                "{ask}: only that is closed"
            );
            let calls = calls.join().unwrap();
            let info = format!("/Items/{ID}/PlaybackInfo ");
            assert!(calls[3].line.contains(&info), "{}", calls[3].line);
        }
    }
}

#[test]
fn closed_title_has_a_terminal_tv_reply() {
    assert_eq!(super::refusal(&Failure::NotListed)["policyRefusal"], true);
    assert_eq!(
        super::refusal(&Failure::AccountClosed)["policyRefusal"],
        true
    );
    assert_ne!(super::refusal(&Failure::Unavailable)["policyRefusal"], true);
}

#[test]
fn closed_image_alone_does_not_expire_the_account() {
    let (address, calls) = serve(vec![(401, vec![])]);
    let server = Server::new(&address).unwrap();
    assert!(
        !server
            .image("/Items/1/Images/Primary", false)
            .unwrap_err()
            .expired()
    );
    calls.join().unwrap();
}

#[test]
fn closed_accounts_do_not_get_password_or_pairing_retry_advice() {
    for status in [401, 403] {
        let (url, calls) = serve(vec![
            (status, vec![]),
            body(CODE),
            body(r#"{"Authenticated":true}"#),
            body(LOGIN),
            (status, vec![]),
            (204, vec![]),
        ]);
        let mut client = Jellyfin::default();
        let failed = login(&mut client, &url);
        assert!(failed["error"].as_str().unwrap().contains("account"));
        request(&mut client, json!({"action":"connect","server":url}));
        let failed = request(&mut client, json!({"action":"poll"}));
        assert_eq!(failed["error"], Failure::AccountClosed.message());
        assert_eq!(failed["expired"], false);
        assert!(failed["user"].is_null());
        let calls = calls.join().unwrap();
        assert!(calls[4].line.contains("/Users/Me"));
        assert!(calls[5].line.contains("/Sessions/Logout"));
    }
}

#[test]
fn review_1667_quick_connect_keeps_an_approval_during_an_outage() {
    let (url, calls) = serve(vec![
        body(CODE),
        body(r#"{"Authenticated":true}"#),
        body(LOGIN),
        (503, vec![]),
    ]);
    let mut client = Jellyfin::default();
    request(&mut client, json!({"action":"connect","server":url}));
    let reply = request(&mut client, json!({"action":"poll"}));
    assert!(reply["user"].is_string(), "{reply}");
    calls.join().unwrap();
}
