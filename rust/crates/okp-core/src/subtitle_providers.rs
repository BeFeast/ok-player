//! On-demand subtitle lookup. The caller checks private-session state before
//! search and again before download. No media path, account or playback URI
//! belongs here. Signed download links stay inside this process.
use crate::{lrclib::percent_encode, srt};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    fmt::Write,
    io::{Cursor, Read},
    sync::Mutex,
    time::{Duration, Instant},
};
use uuid::Uuid;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "Enter the movie title and year, or an IMDb ID such as tt0017136.";
const FAILED: &str = "The subtitle service did not respond. Try again or use Scribe.";
const BAD_FILE: &str = "This release has no readable SRT. Choose another release or use Scribe.";
const EXPIRED: &str = "This result has expired. Search again.";
const LIMIT: usize = 4 * 1024 * 1024;
const TTL: Duration = Duration::from_secs(15 * 60);

#[derive(Clone)]
enum Download {
    Archive { url: String, encoding: String },
    Text(String),
}

// Both providers return temporary links. An ID supplied by a shell cannot
// redirect a download or select an arbitrary host, path or query string.
static LINKS: Mutex<VecDeque<(String, Instant, Download)>> = Mutex::new(VecDeque::new());

struct Candidate {
    title: String,
    language: String,
    provider: String,
    download: Download,
}

fn list(rows: Vec<Candidate>, notice: Option<&str>) -> Result<Value> {
    let mut links = LINKS.lock().map_err(|_| EXPIRED)?;
    links.retain(|(_, at, _)| at.elapsed() < TTL);
    let mut results = vec![];
    for row in rows {
        let id = Uuid::new_v4().to_string();
        results.push(
            json!({"id":id,"title":row.title,"provider":row.provider,"language":row.language}),
        );
        if links.len() >= 512 {
            links.pop_front();
        }
        links.push_back((id, Instant::now(), row.download));
    }
    Ok(json!({"results":results,"notice":notice}))
}

fn read(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = vec![];
    reader
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| BAD_FILE)?;
    if bytes.len() > LIMIT {
        return Err("The subtitle download exceeds 4 MiB.");
    }
    Ok(bytes)
}

fn get(url: &str, wyzie_search: bool) -> Result<Vec<u8>> {
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(12)))
        .timeout_connect(Some(Duration::from_secs(5)))
        .build();
    let response = ureq::Agent::new_with_config(config)
        .get(url)
        .header("User-Agent", "OKPlayer v0.1")
        .call()
        .map_err(|_| FAILED)?;
    match response.status().as_u16() {
        200 => read(response.into_body().into_reader()),
        404 if wyzie_search => Ok(b"[]".to_vec()),
        401 | 403 if wyzie_search => Err("Wyzie rejected this key. Check the key or clear it."),
        402 | 429 => Err("Subtitle provider quota reached. Try another source or use Scribe."),
        _ => Err(FAILED),
    }
}

fn field<'a>(row: &'a Value, name: &str) -> &'a str {
    row[name].as_str().unwrap_or_default().trim()
}

fn label(text: &str) -> String {
    if text.contains(['/', '\\']) || text.chars().any(char::is_control) {
        return String::new();
    }
    text.chars().take(140).collect()
}

fn imdb_id(text: &str) -> Option<String> {
    let n = text.strip_prefix("tt").unwrap_or(text);
    (!n.is_empty()
        && n.len() <= 12
        && n.bytes().all(|b| b.is_ascii_digit())
        && n.bytes().any(|b| b != b'0'))
    .then(|| format!("tt{n:0>7}"))
}

const LANGUAGES: &[(&str, &str)] = &[
    ("eng", "en"),
    ("rus", "ru"),
    ("heb", "he"),
    ("fre", "fr"),
    ("ger", "de"),
    ("spa", "es"),
    ("ita", "it"),
    ("jpn", "ja"),
];

fn query(title: &str, language: &str, imdb: Option<&str>) -> Result<(String, Option<String>)> {
    let title = title.trim();
    if language != "all" && !LANGUAGES.iter().any(|(code, _)| *code == language) {
        return Err(INVALID);
    }
    let id = match imdb.filter(|v| !v.is_empty()) {
        Some(value) => Some(imdb_id(value).ok_or(INVALID)?),
        None => title.strip_prefix("tt").and_then(imdb_id),
    };
    let term = match &id {
        Some(id) => format!("imdbid-{}", &id[2..]),
        None if title.is_empty()
            || title.len() > 512
            || title.contains(['/', '\\'])
            || title.chars().any(char::is_control) =>
        {
            return Err(INVALID);
        }
        // The service redirects mixed case to its canonical form. Construct
        // it here so redirects can stay disabled for every provider.
        None => {
            let search = percent_encode(&title.to_lowercase()).replace("%20", "+");
            format!("query-{search}")
        }
    };
    let mut url = format!("https://rest.opensubtitles.org/search/{term}");
    if language != "all" {
        url.push_str(&format!("/sublanguageid-{language}"));
    }
    Ok((url, id))
}

fn archive_link(link: &str) -> bool {
    let Some(path) = link.strip_prefix("https://dl.opensubtitles.org/en/download/src-api/vrf-")
    else {
        return false;
    };
    path.split_once("/subad/").is_some_and(|(signature, id)| {
        (1..=64).contains(&signature.len())
            && signature.bytes().all(|c| c.is_ascii_hexdigit())
            && (1..=18).contains(&id.len())
            && id.bytes().all(|c| c.is_ascii_digit())
    })
}

fn normalized(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

// Only reuse a movie ID for a second provider when the title and optional
// year agree and the title did not resolve to several different films.
fn resolve(rows: &[Value], title: &str) -> Option<String> {
    let wanted = normalized(title);
    let ids: HashSet<_> = rows
        .iter()
        .filter(|row| {
            field(row, "MovieKind") == "movie"
                && ["MovieName", "MovieNameEng"].iter().any(|name| {
                    let name = normalized(field(row, name));
                    !name.is_empty()
                        && (wanted == name
                            || wanted == format!("{name}{}", field(row, "MovieYear")))
                })
        })
        .filter_map(|row| imdb_id(field(row, "IDMovieImdb")))
        .collect();
    if ids.len() == 1 {
        ids.into_iter().next()
    } else {
        None
    }
}

fn open_rows(rows: &[Value], lang: &str, id: Option<&str>) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    rows.iter()
        .filter_map(|row| {
            let code = field(row, "SubLanguageID");
            let url = field(row, "ZipDownloadLink");
            if (lang != "all" && code != lang)
                || code.len() != 3
                || !code.bytes().all(|c| c.is_ascii_lowercase())
                || id.is_some_and(|wanted| {
                    imdb_id(field(row, "IDMovieImdb")).as_deref() != Some(wanted)
                })
                || !field(row, "SubFormat").eq_ignore_ascii_case("srt")
                || field(row, "SubSumCD") != "1"
                || field(row, "SubBad") == "1"
                || !archive_link(url)
                || !seen.insert(url)
            {
                return None;
            }
            let name = label(field(row, "MovieName"));
            let year = label(field(row, "MovieYear"));
            let release = label(field(row, "SubFileName"));
            let mut title = format!("{name} {year} · {release}");
            if let Ok(fps) = field(row, "MovieFPS").parse::<f32>()
                && (1.0..=120.0).contains(&fps)
            {
                let _ = write!(title, " · {fps} fps");
            }
            if field(row, "SubHearingImpaired") == "1" {
                title.push_str(" · SDH");
            }
            if field(row, "SubForeignPartsOnly") == "1" {
                title.push_str(" · Forced");
            }
            if field(row, "SubAutoTranslation") == "1" {
                title.push_str(" · Machine");
            }
            Some(Candidate {
                title,
                provider: "OpenSubtitles".into(),
                language: code.into(),
                download: Download::Archive {
                    url: url.into(),
                    encoding: field(row, "SubEncoding").chars().take(40).collect(),
                },
            })
        })
        .take(50)
        .collect()
}

fn wyzie_rows(rows: &[Value], language: &str) -> Vec<Candidate> {
    let mut seen = HashSet::new();
    rows.iter()
        .filter_map(|row| {
            let code = field(row, "language").split('-').next()?;
            let lang = LANGUAGES
                .iter()
                .find(|(_, short)| *short == code)
                .map_or(code, |(lang, _)| *lang);
            let url = field(row, "url");
            if (language != "all" && language != lang)
                || !(2..=3).contains(&lang.len())
                || !lang.bytes().all(|c| c.is_ascii_lowercase())
                || row["ai"] == true
                || row["machine"] == true
                || url.len() > 8192
                || !url.starts_with("https://sub.wyzie.io/c/")
                || !url.contains('?')
                || url.contains(['#', '\\'])
                || url.chars().any(char::is_control)
                || !seen.insert(url)
            {
                return None;
            }
            let mut title = label(field(row, "release"));
            if title.is_empty() {
                title = label(field(row, "fileName"));
            }
            if title.is_empty() {
                title = label(field(row, "media"));
            }
            if title.is_empty() {
                title = "Subtitles".into();
            }
            if row["isHearingImpaired"] == true {
                title.push_str(" · SDH");
            }
            Some(Candidate {
                title,
                language: lang.to_owned(),
                provider: format!("Wyzie · {}", label(field(row, "source"))),
                download: Download::Text(format!("{url}&to=srt")),
            })
        })
        .take(30)
        .collect()
}

fn rows(bytes: &[u8]) -> Result<Vec<Value>> {
    serde_json::from_slice(bytes).map_err(|_| FAILED)
}

/// Explicit user search. A supplied Wyzie key opts into its multi-source
/// search (one quota unit per source). No query is sent to Wyzie without it.
pub fn search(title: &str, language: &str, imdb: Option<&str>, key: Option<&str>) -> Result<Value> {
    let (url, id) = query(title, language, imdb)?;
    let open = get(&url, false).and_then(|bytes| rows(&bytes));
    let data = open.as_deref().unwrap_or_default();
    let mut candidates = open_rows(data, language, id.as_deref());
    let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) else {
        open?;
        return list(candidates, None);
    };
    let Some(id) = id.or_else(|| resolve(data, title)) else {
        return list(
            candidates,
            Some("Enter the IMDb ID as the title to search Wyzie for this movie."),
        );
    };
    if key.len() > 512 || key.chars().any(char::is_control) {
        return list(candidates, Some("Check the Wyzie key."));
    }
    let mut url = format!(
        "https://sub.wyzie.io/search?id={id}&source=all&machine=exclude&sort=quality&limit=30&key={}",
        percent_encode(key)
    );
    if let Some((_, code)) = LANGUAGES.iter().find(|(lang, _)| *lang == language) {
        url.push_str(&format!("&language={code}"));
    }
    let wyzie = get(&url, true).and_then(|bytes| rows(&bytes));
    let notice = match wyzie {
        Ok(extra) => {
            // Keep both providers visible even in a short list.
            let mut other = wyzie_rows(&extra, language);
            let remainder = candidates.split_off(candidates.len().min(3));
            candidates.append(&mut other);
            candidates.extend(remainder);
            open.err()
        }
        Err(message) => Some(message),
    };
    list(candidates, notice)
}

fn unpack(bytes: Vec<u8>, encoding: &str) -> Result<String> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|_| BAD_FILE)?;
    if zip.len() > 32 {
        return Err(BAD_FILE);
    }
    let mut srt = None;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|_| BAD_FILE)?;
        if entry.is_file() && entry.name().to_ascii_lowercase().ends_with(".srt") {
            if srt.is_some() || entry.size() > LIMIT as u64 {
                return Err(BAD_FILE);
            }
            srt = Some(read(entry)?);
        }
    }
    let bytes = srt.ok_or(BAD_FILE)?;
    if let Ok(text) = std::str::from_utf8(&bytes) {
        return Ok(text.to_owned());
    }
    let codec = encoding_rs::Encoding::for_label(encoding.as_bytes()).ok_or(BAD_FILE)?;
    let (text, _, errors) = codec.decode(&bytes);
    if errors {
        Err(BAD_FILE)
    } else {
        Ok(text.into_owned())
    }
}

fn stamp(s: f64) -> String {
    let ms = (s * 1000.0).round() as u64;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        ms / 60_000 % 60,
        ms / 1000 % 60,
        ms % 1000
    )
}

// Re-emit plain cues. Ignore archive filenames, attachments, formatting,
// executable player directives and non-subtitle material around the SRT.
fn sanitize(text: &str) -> Result<String> {
    if text.contains('\0') || text.lines().any(|line| line.len() > 32768) {
        return Err(BAD_FILE);
    }
    let mut output = String::new();
    for (index, cue) in srt::parse(Some(text)).into_iter().enumerate() {
        if cue.end_seconds <= cue.start_seconds
            || cue.end_seconds >= 360_000.0
            || cue.text.len() > 32768
        {
            return Err(BAD_FILE);
        }
        let line = cue
            .text
            .replace('{', "｛")
            .replace('}', "｝")
            .replace('<', "‹")
            .replace('>', "›");
        let _ = writeln!(
            output,
            "{}\n{} --> {}\n{line}\n",
            index + 1,
            stamp(cue.start_seconds),
            stamp(cue.end_seconds)
        );
        if output.len() > LIMIT {
            return Err(BAD_FILE);
        }
    }
    if output.is_empty() {
        Err(BAD_FILE)
    } else {
        Ok(output)
    }
}

/// Download the chosen result only, for a preview before attachment.
pub fn fetch(id: &str) -> Result<String> {
    let download = LINKS
        .lock()
        .map_err(|_| EXPIRED)?
        .iter()
        .find(|(key, at, _)| key == id && at.elapsed() < TTL)
        .map(|(_, _, download)| download.clone())
        .ok_or(EXPIRED)?;
    let text = match download {
        Download::Archive { url, encoding } => unpack(get(&url, false)?, &encoding)?,
        Download::Text(url) => String::from_utf8(get(&url, false)?).map_err(|_| BAD_FILE)?,
    };
    sanitize(&text)
}

#[cfg(test)]
mod tests;
