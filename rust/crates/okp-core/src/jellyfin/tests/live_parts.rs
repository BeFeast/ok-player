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
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let films = request(&mut client, list);
    let films = films["entries"].as_array().expect("films").clone();
    assert!(!films.is_empty(), "no films");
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
            stop(&mut client);
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong[..wrong.len().min(25)].join("\n")
    );
}

/// `OKP_JUMP`: seconds of the jump. Right after a film was opened: how long until the part at the
/// place begins to come, and does it begin where the list says?
#[test]
#[ignore = "needs a Jellyfin server"]
fn a_jump_right_after_the_opening_is_measured() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let to: f64 = std::env::var("OKP_JUMP").unwrap().parse().unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let films = request(&mut client, list)["entries"].clone();
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .build()
        .new_agent();
    for film in films.as_array().unwrap() {
        let title = film["title"].as_str().unwrap_or("?");
        let play = json!({"action":"tvplay","id":film["video"]["id"],"start":0.0});
        let reply = request(&mut client, play);
        let url = reply["stream"].as_str().unwrap();
        let origin = &url[..url[7..].find('/').unwrap() + 7];
        let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
        let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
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
        let part = |index: usize| format!("{origin}{}", parts[index].1);
        load(&part(0));
        let first = parts.iter().rposition(|part| part.0 <= to).unwrap();
        let asked = std::time::Instant::now();
        let mut response = agent.get(part(first)).call().unwrap();
        let mut bytes = vec![0; 1];
        let mut body = response.body_mut().as_reader();
        body.read_exact(&mut bytes).unwrap();
        let came = asked.elapsed().as_millis();
        body.read_to_end(&mut bytes).unwrap();
        let whole = asked.elapsed().as_millis();
        let mut wrong = Vec::new();
        let last = (first + 4).min(parts.len() - 1);
        for (index, listed) in parts.iter().enumerate().take(last).skip(first) {
            if index > first {
                bytes = load(&part(index));
            }
            let real = begins(&bytes, track);
            if (real - listed.0).abs() > 0.3 {
                wrong.push(format!("{index}: {:.2} is {real:.2}", listed.0));
            }
        }
        // And on from there, as soon as it plays.
        let second = (first + 7).min(parts.len() - 2);
        let asked = std::time::Instant::now();
        let mut response = agent.get(part(second)).call().unwrap();
        let mut body = response.body_mut().as_reader();
        let mut bytes = vec![0; 1];
        body.read_exact(&mut bytes).unwrap();
        let then = asked.elapsed().as_millis();
        body.read_to_end(&mut bytes).unwrap();
        let real = begins(&bytes, track);
        if (real - parts[second].0).abs() > 0.3 {
            wrong.push(format!("{second}: {:.2} is {real:.2}", parts[second].0));
        }
        println!(
            "THEN {then} ms, {:.0} s on",
            parts[second].0 - parts[first].0
        );
        println!(
            "JUMP {to} {title}: part {first} at {:.2}, first byte {came} ms, whole {whole} ms, wrong {wrong:?}",
            parts[first].0
        );
        stop(&mut client);
    }
}

/// `OKP_CASE`: `drag` for five jumps in a second, `skips` for ten short ones, `leave-` and
/// milliseconds to close the film so soon after those, or after how many milliseconds of a jump the film is
/// closed. Whoever runs it looks at what the server still does.
#[test]
#[ignore = "needs a Jellyfin server"]
fn a_film_is_closed_or_dragged_right_after_a_jump() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let case = std::env::var("OKP_CASE").unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let play = json!({"action":"tvplay","id":film,"start":0.0});
    let reply = request(&mut client, play);
    let url = reply["stream"].as_str().unwrap();
    let origin = &url[..url[7..].find('/').unwrap() + 7];
    let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
    let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
    let (parts, starts) = listed(&main);
    let part = |index: usize| format!("{origin}{}", parts[index]);
    load(&part(0));
    let ask = |uri: String| {
        std::thread::spawn(move || {
            let agent = ureq::Agent::config_builder()
                .proxy(None)
                .build()
                .new_agent();
            let asked = std::time::Instant::now();
            let came = agent.get(uri).call().is_ok();
            (came, asked.elapsed().as_millis())
        })
    };
    if let Some(pause) = case.strip_prefix("leave-") {
        // Ten short steps, and the film is closed so many milliseconds after the last.
        for press in 1..=10 {
            let place = starts.iter().rposition(|at| *at <= f64::from(press) * 10.0);
            ask(part(place.unwrap()));
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_millis(pause.parse().unwrap()));
        stop(&mut client);
        return;
    }
    if case == "drag" || case == "skips" {
        let (places, pause) = if case == "drag" {
            (vec![5, 9, 13, 17, 21], 200)
        } else {
            // Ten seconds ahead, ten times.
            let at = |press: usize| starts.iter().rposition(|at| *at <= press as f64 * 10.0);
            ((1..=10).map(|press| at(press).unwrap()).collect(), 100)
        };
        let asked: Vec<_> = places
            .iter()
            .map(|index| {
                let asked = ask(part(*index));
                std::thread::sleep(std::time::Duration::from_millis(pause));
                asked
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|asked| asked.join().unwrap())
            .collect();
        println!("CASE {case} {places:?}: {asked:?}");
        assert!(asked.last().unwrap().0);
    } else {
        let _asked = ask(part(14));
        std::thread::sleep(std::time::Duration::from_millis(case.parse().unwrap()));
        println!("CASE closed after {case} ms");
        stop(&mut client);
        return;
    }
    stop(&mut client);
}

/// `OKP_START`: seconds from which the film goes on. How long until its first part has begun to come,
/// and is it the one that the list names?
#[test]
#[ignore = "needs a Jellyfin server"]
fn a_film_that_goes_on_from_its_middle_is_measured() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let start: f64 = std::env::var("OKP_START").unwrap().parse().unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let asked = std::time::Instant::now();
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":film,"start":start}),
    );
    let url = reply["stream"].as_str().unwrap();
    let origin = &url[..url[7..].find('/').unwrap() + 7];
    let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
    let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
    let header = main.split("URI=\"").nth(1).unwrap();
    let header = load(&format!("{origin}{}", header.split('"').next().unwrap()));
    let (parts, starts) = listed(&main);
    // The player begins earlier by the longest part.
    let longest = main.split("#EXT-X-TARGETDURATION:").nth(1).unwrap();
    let longest: f64 = longest.lines().next().unwrap().parse().unwrap();
    let first = starts.iter().rposition(|at| *at <= start - longest);
    let first = first.unwrap();
    let mut wrong = Vec::new();
    let mut came = 0;
    for index in first..first + 6 {
        let bytes = load(&format!("{origin}{}", parts[index]));
        if index == first {
            came = asked.elapsed().as_millis();
        }
        let real = begins(&bytes, picture(&header));
        if (real - starts[index]).abs() > 0.3 {
            wrong.push(format!("{index}: {:.2} is {real:.2}", starts[index]));
        }
    }
    println!("RESUME {start}: part {first} whole after {came} ms, wrong {wrong:?}");
    stop(&mut client);
}

/// The process ends right after, as an app is put to sleep. Nothing may be left at the server.
/// `OKP_BACK_PARTS`: first to the second `OKP_TO`, or two minutes ahead, and at once so many parts back from there.
/// `OKP_WATCH`: seconds. A player that keeps 40 s ahead, with two parts asked for at once: how soon
/// does it begin, and how often does it stand still?
#[test]
#[ignore = "needs a Jellyfin server"]
fn a_film_is_watched() {
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let most: f64 = std::env::var("OKP_WATCH").unwrap().parse().unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let begun = Instant::now();
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":film,"start":0.0}),
    );
    let url = reply["stream"].as_str().unwrap();
    let origin = &url[..url[7..].find('/').unwrap() + 7];
    let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
    let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
    let header = main.split("URI=\"").nth(1).unwrap();
    load(&format!("{origin}{}", header.split('"').next().unwrap()));
    let (parts, starts) = listed(&main);
    let back: Option<usize> = std::env::var("OKP_BACK_PARTS")
        .ok()
        .and_then(|n| n.parse().ok());
    let mut from = 0;
    if let Some(back) = back {
        let part = |index: usize| format!("{origin}{}", parts[index]);
        load(&part(0));
        load(&part(1));
        let place = std::env::var("OKP_TO").ok().and_then(|at| at.parse().ok());
        let place = place.unwrap_or(120.0);
        let to = starts.iter().rposition(|at| *at <= place).unwrap();
        let left = part(to);
        std::thread::spawn(move || {
            let agent = ureq::Agent::config_builder()
                .proxy(None)
                .build()
                .new_agent();
            let _ = agent
                .get(left)
                .call()
                .map(|mut it| it.body_mut().read_to_vec());
        });
        std::thread::sleep(Duration::from_millis(100));
        from = to - back;
    }
    let begun = if back.is_some() {
        Instant::now()
    } else {
        begun
    };
    let (most, watched) = (starts[from] + most, most);
    let count = starts.iter().filter(|at| **at < most).count();
    let (came, next, place) = (
        Mutex::new(vec![false; count + 1]),
        Mutex::new(from),
        Mutex::new(starts[from]),
    );
    let (mut first, mut stops, mut still) = (0, 0, Duration::ZERO);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                loop {
                    let part = {
                        let mut next = next.lock().unwrap();
                        *next += 1;
                        *next - 1
                    };
                    if part >= count {
                        return;
                    }
                    while starts[part] > *place.lock().unwrap() + 40.0 {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    if *place.lock().unwrap() == f64::MAX {
                        return; // it is over
                    }
                    load(&format!("{origin}{}", parts[part]));
                    came.lock().unwrap()[part] = true;
                }
            });
        }
        let (mut plays, mut last) = (false, Instant::now());
        loop {
            std::thread::sleep(Duration::from_millis(10));
            let step = last.elapsed();
            last = Instant::now();
            let mut place = place.lock().unwrap();
            let part = starts.iter().rposition(|at| *at <= *place).unwrap();
            if part >= count || *place >= most {
                *place = f64::MAX;
                break;
            }
            let is_here = came.lock().unwrap()[part];
            if is_here {
                *place += step.as_secs_f64();
                if first == 0 {
                    first = begun.elapsed().as_millis();
                }
            } else if first > 0 {
                still += step;
                stops += usize::from(plays);
            }
            if last.duration_since(begun).as_secs_f64() > watched + 60.0 {
                println!("WATCH gave up at {:.1} s", *place);
                *place = f64::MAX; // a part never came
                break;
            }
            plays = is_here;
        }
    });
    println!(
        "WATCH {watched} s, {back:?} parts back: began after {first} ms, stood still {stops} times, {still:?}"
    );
    stop(&mut client);
}

/// The server cannot be reached for a while in the middle of a film, and the player asks again each
/// second. Whoever runs it cuts the connection at `AWAY`, and counts at `HOLD`.
#[test]
#[ignore = "needs a Jellyfin server"]
fn a_server_that_is_away_is_measured() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":film,"start":0.0}),
    );
    let url = reply["stream"].as_str().unwrap();
    let origin = &url[..url[7..].find('/').unwrap() + 7];
    let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
    let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
    let (parts, _) = listed(&main);
    let agent = ureq::Agent::config_builder()
        .proxy(None)
        .build()
        .new_agent();
    let (mut failed, mut came) = (0, 0);
    let begun = std::time::Instant::now();
    for (index, path) in parts.iter().enumerate().take(20) {
        if index == 2 {
            println!("AWAY");
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        while begun.elapsed().as_secs() < 90 {
            let answer = agent.get(format!("{origin}{path}")).call();
            if answer.is_ok_and(|mut it| it.body_mut().read_to_vec().is_ok_and(|it| !it.is_empty()))
            {
                came += 1;
                break;
            }
            failed += 1;
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    }
    println!("OUT and back: {failed} tries failed, {came} of 20 parts came");
    println!("HOLD");
    std::thread::sleep(std::time::Duration::from_secs(4));
    stop(&mut client);
}

/// Ten steps back, one part each, as fast as they are pressed. Whoever runs it looks at the server
/// between `HOLD` and the end.
#[test]
#[ignore = "needs a Jellyfin server"]
fn many_steps_back_are_measured() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":film,"start":0.0}),
    );
    let url = reply["stream"].as_str().unwrap();
    let origin = &url[..url[7..].find('/').unwrap() + 7];
    let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
    let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
    let (parts, starts) = listed(&main);
    let part = |index: usize| format!("{origin}{}", parts[index]);
    load(&part(0));
    let to = starts.iter().rposition(|at| *at <= 200.0).unwrap();
    load(&part(to));
    std::thread::scope(|scope| {
        for step in 1..10 {
            let uri = part(to - step);
            scope.spawn(move || {
                let agent = ureq::Agent::config_builder()
                    .proxy(None)
                    .build()
                    .new_agent();
                let _ = agent.get(uri).call();
            });
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let asked = std::time::Instant::now();
        let size = load(&part(to - 10)).len();
        println!(
            "STEPS back: {} ms, {size} bytes",
            asked.elapsed().as_millis()
        );
    });
    println!("HOLD");
    std::thread::sleep(std::time::Duration::from_secs(4));
    stop(&mut client);
}

/// A jump of four minutes, and the player asks for three parts at once. Whoever runs it counts how
/// often the server began.
#[test]
#[ignore = "needs a Jellyfin server"]
fn three_parts_after_a_far_jump_are_measured() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":film,"start":0.0}),
    );
    let url = reply["stream"].as_str().unwrap();
    let origin = &url[..url[7..].find('/').unwrap() + 7];
    let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
    let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
    let (parts, starts) = listed(&main);
    let part = |index: usize| format!("{origin}{}", parts[index]);
    load(&part(0));
    let to = starts.iter().rposition(|at| *at <= 240.0).unwrap();
    let asked = std::time::Instant::now();
    std::thread::scope(|scope| {
        let asked = [to, to + 1, to + 2].map(|index| {
            let uri = part(index);
            let one = scope.spawn(move || (load(&uri).len(), asked.elapsed().as_millis()));
            std::thread::sleep(std::time::Duration::from_millis(3));
            one
        });
        let came = asked.map(|one| one.join().unwrap());
        println!("THREE after a far jump, {to} parts on: bytes and ms {came:?}");
    });
    stop(&mut client);
}

/// A jump two minutes ahead, and at once back to where the film was.
#[test]
#[ignore = "needs a Jellyfin server"]
fn a_jump_that_is_taken_back_is_measured() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let reply = request(
        &mut client,
        json!({"action":"tvplay","id":film,"start":0.0}),
    );
    let url = reply["stream"].as_str().unwrap();
    let origin = &url[..url[7..].find('/').unwrap() + 7];
    let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
    let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
    let (parts, starts) = listed(&main);
    let part = |index: usize| format!("{origin}{}", parts[index]);
    load(&part(0));
    load(&part(1));
    let to = part(starts.iter().rposition(|at| *at <= 120.0).unwrap());
    std::thread::scope(|scope| {
        scope.spawn(move || {
            let agent = ureq::Agent::config_builder()
                .proxy(None)
                .build()
                .new_agent();
            let _ = agent.get(to).call();
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        let asked = std::time::Instant::now();
        load(&part(1));
        println!("TAKEN back: {} ms", asked.elapsed().as_millis());
    });
    stop(&mut client);
}

/// `OKP_BACK`: how many times. A jump two minutes ahead, and as soon as that part is there, the one
/// before it. Is it whole at once?
#[test]
#[ignore = "needs a Jellyfin server"]
fn a_little_back_after_a_jump_is_whole() {
    let mut client = signed_in();
    let root = std::env::var("OKP_JELLYFIN_ROOT").unwrap();
    let list = json!({"action":"children","root":root,"parent":root,"offset":0});
    let film = request(&mut client, list)["entries"][0]["video"]["id"].clone();
    let mut whole = None;
    let mut wrong = 0;
    for run in 0..=std::env::var("OKP_BACK").unwrap().parse().unwrap() {
        let play = json!({"action":"tvplay","id":film,"start":0.0});
        let reply = request(&mut client, play);
        let url = reply["stream"].as_str().unwrap();
        let origin = &url[..url[7..].find('/').unwrap() + 7];
        let text = |uri: &str| String::from_utf8(load(uri)).unwrap();
        let main = text(&format!("{origin}{}", text(url).lines().last().unwrap()));
        let (parts, starts) = listed(&main);
        let part = |index: usize| load(&format!("{origin}{}", parts[index])).len();
        let to = starts.iter().rposition(|at| *at <= 120.0).unwrap();
        part(0);
        if run == 0 {
            // Without a jump back, and only once the copy is past it.
            whole = Some([to - 1, to, to + 1].map(part));
        } else {
            part(to);
            let asked = std::time::Instant::now();
            let back = part(to - 1);
            let came = asked.elapsed().as_millis();
            let sizes = [back, part(to), part(to + 1)];
            wrong += usize::from(Some(sizes) != whole);
            println!("BACK {run}: {came} ms, {sizes:?} of {:?}", whole.unwrap());
        }
        stop(&mut client);
    }
    assert_eq!(wrong, 0);
}

fn stop(client: &mut Jellyfin) {
    let asked = std::time::Instant::now();
    request(client, json!({"action":"tvstop"}));
    let stopped = asked.elapsed().as_millis();
    while request(client, json!({"action":"tvtimes"}))["ending"] == true {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    println!(
        "CASE stopped in {stopped} ms, ended in {} ms",
        asked.elapsed().as_millis()
    );
}

/// The addresses of the parts, and where they begin.
fn listed(main: &str) -> (Vec<&str>, Vec<f64>) {
    let (mut parts, mut starts, mut end) = (Vec::new(), Vec::new(), 0.0);
    for line in main.lines() {
        if let Some(length) = line.strip_prefix("#EXTINF:") {
            starts.push(end);
            end += length.split(',').next().unwrap().parse::<f64>().unwrap();
        } else if line.starts_with('/') {
            parts.push(line);
        }
    }
    (parts, starts)
}

fn signed_in() -> Jellyfin {
    let server = std::env::var("OKP_JELLYFIN").unwrap();
    let mut client = Jellyfin::default();
    let who = json!({"action":"login","server":server,"username":"Ada","password":"for the check"});
    let reply = request(&mut client, who);
    assert!(reply["error"].is_null(), "{reply}");
    let shown = json!({"action":"visibility","libraries":true,"private_session":false,
        "show_adult":false,"private_libraries":[format!("{:032x}",99)]});
    request(&mut client, shown);
    client
}
