//! With a real Jellyfin server: is a part of a copied film where the list for the player says?
//! `OKP_JELLYFIN`: its address, with the user "Ada". `OKP_JELLYFIN_ROOT`: the library with the
//! films. Not in the usual run.
use super::*;

fn load(uri: &str) -> Vec<u8> {
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .build()
        .new_agent();
    let mut response = agent.get(uri).call().unwrap();
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .read_to_end(&mut bytes)
        .unwrap();
    bytes
}

fn boxes(mut data: &[u8]) -> Vec<(&[u8], &[u8])> {
    let mut found = Vec::new();
    while data.len() >= 8 {
        let size = u32::from_be_bytes(data[..4].try_into().unwrap()) as usize;
        found.push((&data[4..8], &data[8..size]));
        data = &data[size..];
    }
    found
}

fn inside<'a>(data: &'a [u8], path: &[&[u8]]) -> Option<&'a [u8]> {
    path.iter().try_fold(data, |data, name| {
        Some(boxes(data).into_iter().find(|(kind, _)| kind == name)?.1)
    })
}

fn word(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(data[at..at + 4].try_into().unwrap())
}

/// The number of the picture track in the header, and its ticks in a second.
fn picture(header: &[u8]) -> (u32, f64) {
    let tracks = boxes(inside(header, &[b"moov"]).unwrap());
    let mut tracks = tracks.iter().filter(|(kind, _)| kind == b"trak");
    let track = tracks
        .find(|(_, body)| inside(body, &[b"mdia", b"hdlr"]).unwrap()[8..12] == *b"vide")
        .unwrap()
        .1;
    let (head, media) = (
        inside(track, &[b"tkhd"]).unwrap(),
        inside(track, &[b"mdia", b"mdhd"]).unwrap(),
    );
    let at = |version: u8| if version == 1 { 20 } else { 12 };
    (
        word(head, at(head[0])),
        f64::from(word(media, at(media[0]))),
    )
}

/// The second at which the picture of a part begins.
fn begins(part: &[u8], (track, scale): (u32, f64)) -> f64 {
    let runs = boxes(part);
    let runs = runs.iter().filter(|(kind, _)| kind == b"moof");
    let mut runs = runs.flat_map(|(_, body)| boxes(body));
    let run = runs
        .find(|(kind, body)| kind == b"traf" && word(inside(body, &[b"tfhd"]).unwrap(), 4) == track)
        .unwrap()
        .1;
    let time = inside(run, &[b"tfdt"]).unwrap();
    let ticks = if time[0] == 1 {
        u64::from_be_bytes(time[4..12].try_into().unwrap())
    } else {
        u64::from(word(time, 4))
    };
    ticks as f64 / scale
}

#[test]
#[ignore = "needs a Jellyfin server"]
fn the_parts_of_a_real_server_begin_where_the_list_says() {
    let server = std::env::var("OKP_JELLYFIN").unwrap();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let mut client = Jellyfin::default();
    let who = json!({"action":"login","server":server,"username":"Ada","password":"for the check"});
    let reply = request(&mut client, who);
    assert!(reply["error"].is_null(), "{reply}");
    let shown = json!({"action":"visibility","libraries":true,"private_session":false,
        "show_adult":false,"private_libraries":[format!("{:032x}",99)]});
    request(&mut client, shown);
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let films = request(&mut client, list);
    let films = films["entries"].as_array().expect("films").clone();
    assert!(films.len() >= 2, "{films:?}");
    let mut wrong = Vec::new();
    for film in films {
        let title = film["title"].as_str().unwrap_or("?").to_owned();
        // Opened at the beginning, and at a kept place.
        for start in [0.0, 120.0] {
            let play = json!({"action":"tvplay","id":film["video"]["id"],"start":start});
            let reply = request(&mut client, play);
            assert_eq!(reply["copied"], true, "{title}: {reply}");
            let url = reply["stream"].as_str().unwrap();
            let origin = &url[..url[7..].find('/').unwrap() + 7];
            let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
            let master = text(url);
            let main = text(&format!("{origin}{}", master.lines().last().unwrap()));
            let header = main.split("URI=\"").nth(1).unwrap();
            let header = load(&format!("{origin}{}", header.split('"').next().unwrap()));
            let track = picture(&header);
            let (mut parts, mut at) = (Vec::new(), 0.0);
            let mut lines = main.lines();
            while let Some(line) = lines.next() {
                if let Some(length) = line.strip_prefix("#EXTINF:") {
                    parts.push((at, lines.next().unwrap()));
                    at += length.split(',').next().unwrap().parse::<f64>().unwrap();
                }
            }
            // On from the place, far ahead, back, and then to each part from another one far away.
            let place = parts.iter().rposition(|part| part.0 <= start).unwrap();
            let last = parts.len() - 2;
            let mut order = vec![
                place,
                place + 1,
                place + 2,
                last,
                3,
                4,
                5,
                last / 2,
                last / 2 + 1,
            ];
            // Each jump makes the server begin again.
            if start == 0.0 {
                // As it was seen on a television: played for a while, and then back.
                let at = |time: f64| parts.iter().rposition(|part| part.0 <= time).unwrap();
                order.extend(0..=at(157.0));
                order.extend([at(80.0), at(80.0) + 1, at(60.0), 0]);
                let half = last / 2;
                order.extend((0..half).flat_map(|part| [part, part + half]));
            }
            for part in order {
                let (listed, path) = parts[part];
                let real = begins(&load(&format!("{origin}{path}")), track);
                // The picture is decoded a few frames before it is shown.
                if (real - listed).abs() > 0.3 {
                    wrong.push(format!("{title}, from {start}: part {part} is listed at {listed:.2} and begins at {real:.2}"));
                }
            }
            println!(
                "{title}, from {start}: {} parts, wrong so far {}",
                parts.len(),
                wrong.len()
            );
            request(&mut client, json!({"action":"tvstop"}));
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(25)].join("\n")
    );
}
