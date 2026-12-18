//! Public catalogue lookup for a single card. The only part of the local
//! item sent is a cleaned title. The year disambiguates matches locally.
//! Never follow provider-supplied URLs or send a filename, path or sidecar.
use super::{PRIVATE, VideoKind};
use crate::lrclib::percent_encode;
use crate::url_poster::{encode_poster_jpeg, fetch_image};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::Read;
use std::time::Duration;

const FAILED: &str = "Could not load online descriptions. Try again later.";
const MISSING: &str = "No unambiguous match for this title and year.";
const SERVICE: &str = "https://v3-cinemeta.strem.io";
const LIMIT: u64 = 2 * 1024 * 1024;

pub(super) fn eligible(title: &str) -> bool {
    (1..=100).contains(&title.chars().count())
        && title
            .chars()
            .all(|ch| ch.is_alphanumeric() || " '-–—’&,:!?".contains(ch))
}

fn get(url: &str) -> Result<Value, &'static str> {
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .timeout_global(Some(Duration::from_secs(10)))
        .timeout_connect(Some(Duration::from_secs(4)))
        .build();
    let response = ureq::Agent::new_with_config(config)
        .get(url)
        .header("Accept", "application/json")
        .call()
        .map_err(|_| FAILED)?;
    if response.status().as_u16() != 200 {
        return Err(FAILED);
    }
    let mut data = Vec::new();
    response
        .into_body()
        .into_reader()
        .take(LIMIT + 1)
        .read_to_end(&mut data)
        .map_err(|_| FAILED)?;
    if data.len() as u64 > LIMIT {
        return Err(FAILED);
    }
    serde_json::from_slice(&data).map_err(|_| FAILED)
}

fn details(
    title: &str,
    year: Option<u16>,
    kind: VideoKind,
    permitted: &impl Fn() -> bool,
    fetch: impl Fn(&str) -> Result<Value, &'static str>,
) -> Result<(String, Value), &'static str> {
    let category = match kind {
        VideoKind::Movie => "movie",
        VideoKind::Episode => "series",
        VideoKind::File => return Err(MISSING),
    };
    if !eligible(title) || !permitted() {
        return Err(PRIVATE);
    }
    let response = fetch(&format!(
        "{SERVICE}/catalog/{category}/top/search={}.json",
        percent_encode(title)
    ))?;
    let matches = |row: &Value| {
        row["type"] == category
            && row["name"]
                .as_str()
                .is_some_and(|name| name.to_lowercase() == title.to_lowercase())
            && year.is_none_or(|expected| {
                row["releaseInfo"]
                    .as_str()
                    .and_then(|info| info.get(..4))
                    .and_then(|value| value.parse::<u16>().ok())
                    == Some(expected)
            })
    };
    let mut candidates = response["metas"]
        .as_array()
        .ok_or(MISSING)?
        .iter()
        .filter(|row| matches(row));
    let id = candidates
        .next()
        .and_then(|row| row["id"].as_str())
        .ok_or(MISSING)?;
    if candidates.next().is_some()
        || !id.strip_prefix("tt").is_some_and(|digits| {
            (7..=12).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit())
        })
    {
        return Err(MISSING);
    }
    if !permitted() {
        return Err(PRIVATE);
    }
    let data = fetch(&format!("{SERVICE}/meta/{category}/{id}.json"))?;
    let meta = &data["meta"];
    if meta["id"] != id || !matches(meta) {
        return Err(MISSING);
    }
    let cast: Vec<_> = meta["cast"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .take(12)
        .map(|s| s.chars().take(100).collect::<String>())
        .collect();
    let overview = meta["description"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .take(2500)
        .collect::<String>();
    Ok((id.to_owned(), json!({"overview":overview,"cast":cast})))
}

pub(super) fn lookup(
    title: &str,
    year: Option<u16>,
    kind: VideoKind,
    permitted: impl Fn() -> bool,
) -> Result<Value, &'static str> {
    let (id, mut result) = details(title, year, kind, &permitted, get)?;
    if !permitted() {
        return Err(PRIVATE);
    }
    if let Ok(poster) = fetch_image(
        &format!("https://images.metahub.space/poster/small/{id}/img"),
        0,
    )
    .and_then(|bytes| encode_poster_jpeg(&bytes))
    {
        result["poster"] = Value::String(STANDARD.encode(poster));
    }
    if !permitted() {
        return Err(PRIVATE);
    }
    Ok(json!({"details":result}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn only_an_exact_title_and_year_can_fetch_details_and_only_the_title_leaves_the_machine() {
        let title = "Test & Example";
        let movie = json!({"id":"tt1234567", "name":title, "releaseInfo":"2021", "type":"movie", "cast":["Actor"], "description":"Example"});
        let call = |url: &str| match url {
            "https://v3-cinemeta.strem.io/catalog/movie/top/search=Test%20%26%20Example.json" => {
                Ok(json!({"metas":[movie]}))
            }
            "https://v3-cinemeta.strem.io/meta/movie/tt1234567.json" => Ok(json!({"meta":movie})),
            _ => panic!("unapproved target"),
        };
        let (_, info) = details(title, Some(2021), VideoKind::Movie, &|| true, call).unwrap();
        assert_eq!(info["cast"][0], "Actor");
        assert_eq!(
            details(title, Some(2020), VideoKind::Movie, &|| true, call),
            Err(MISSING)
        );
        assert_eq!(
            details(title, Some(2021), VideoKind::Movie, &|| true, |_| Ok(
                json!({"metas":[movie,movie]})
            )),
            Err(MISSING)
        );
    }

    #[test]
    fn private_switch_blocks_the_next_request_and_a_clip_never_makes_one() {
        let count = Cell::new(0_u32);
        let call = |_: &str| {
            count.set(count.get() + 1);
            Ok(
                json!({"metas":[{"id":"tt1234567","name":"Test","type":"movie","releaseInfo":"2021"}]}),
            )
        };
        for title in ["folder/path", "screen.mov", "movie?query=token"] {
            assert!(details(title, Some(2021), VideoKind::Movie, &|| true, call).is_err());
        }
        assert!(details("Test", None, VideoKind::File, &|| true, call).is_err());
        assert_eq!(count.get(), 0);
        assert_eq!(
            details(
                "Test",
                Some(2021),
                VideoKind::Movie,
                &|| count.get() == 0,
                call
            ),
            Err(PRIVATE)
        );
        assert_eq!(count.get(), 1);
    }
}
