//! Shared signing material for youtube.com Innertube requests.
//!
//! Both the direct signed player ([`crate::youtube_direct_signed`]) and the
//! read-only browse client ([`crate::youtube_browse`]) sign requests the same
//! way: only unexpired `youtube.com` cookies go into the `Cookie` header, the
//! `Authorization` header carries `SAPISIDHASH` / `SAPISID1PHASH` /
//! `SAPISID3PHASH` over the fixed `https://www.youtube.com` origin, and
//! `Set-Cookie` rotations in a reply are turned back into [`WebCookie`]
//! updates the shell writes to its store.

use std::io::Read;

use crate::youtube_access::WebCookie;
use crate::youtube_open::host_matches_domain;

/// The origin every signed Innertube request names, whatever host it is sent to.
pub(crate) const YOUTUBE_ORIGIN: &str = "https://www.youtube.com";

/// Host a `Set-Cookie` without a `Domain` attribute belongs to.
pub(crate) const YOUTUBE_WEB_HOST: &str = "www.youtube.com";

pub(crate) fn read_bounded(body: ureq::Body, max_bytes: usize) -> Option<Vec<u8>> {
    let mut bytes = Vec::new();
    body.into_reader()
        .take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= max_bytes).then_some(bytes)
}

pub(crate) fn is_youtube_cookie_domain(domain: &str) -> bool {
    let host = domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    !host.is_empty() && host_matches_domain(&host, "youtube.com")
}

pub(crate) fn filter_youtube_cookies(cookies: &[WebCookie], now_unix: u64) -> Vec<&WebCookie> {
    let cutoff = now_unix.min(i64::MAX as u64) as i64;
    cookies
        .iter()
        .filter(|cookie| {
            is_youtube_cookie_domain(&cookie.domain)
                && cookie.expires.is_none_or(|exp| exp == 0 || exp > cutoff)
                && !cookie.name.is_empty()
                && cookie.name.is_ascii()
                && !cookie
                    .name
                    .bytes()
                    .any(|b| b <= 0x1f || b == 0x7f || matches!(b, b'=' | b';' | b' ' | b'\t'))
                && !cookie
                    .value
                    .bytes()
                    .any(|b| b <= 0x1f || b == 0x7f || b == b';')
        })
        .collect()
}

pub(crate) fn format_cookie_header(cookies: &[&WebCookie]) -> String {
    let mut header = String::new();
    for cookie in cookies {
        if !header.is_empty() {
            header.push_str("; ");
        }
        header.push_str(&cookie.name);
        header.push('=');
        header.push_str(&cookie.value);
    }
    header
}

pub(crate) fn build_sapisidhash(cookies: &[&WebCookie], now_unix: u64) -> Option<String> {
    let find_cookie = |name: &str| -> Option<&str> {
        cookies
            .iter()
            .rfind(|c| c.name == name && !c.value.is_empty())
            .map(|c| c.value.as_str())
    };
    let sapisid_direct = find_cookie("SAPISID");
    let p1 = find_cookie("__Secure-1PAPISID");
    let p3 = find_cookie("__Secure-3PAPISID");
    let sapisid = sapisid_direct.or(p3);

    let mut parts = Vec::new();
    for (scheme, sid) in [
        ("SAPISIDHASH", sapisid),
        ("SAPISID1PHASH", p1),
        ("SAPISID3PHASH", p3),
    ] {
        let Some(sid) = sid else { continue };
        let input = format!("{now_unix} {sid} {YOUTUBE_ORIGIN}");
        let digest = sha1_hex(input.as_bytes());
        parts.push(format!("{scheme} {now_unix}_{digest}"));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// Pure-Rust RFC 3174 SHA-1 digest rendered as 40 lowercase hex characters.
pub(crate) fn sha1_hex(data: &[u8]) -> String {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    let mut w = [0u32; 80];
    for chunk in padded.as_chunks::<64>().0 {
        for (i, word) in w.iter_mut().take(16).enumerate() {
            let offset = i * 4;
            *word = u32::from_be_bytes([
                chunk[offset],
                chunk[offset + 1],
                chunk[offset + 2],
                chunk[offset + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut hex = String::with_capacity(40);
    for word in state {
        for byte in word.to_be_bytes() {
            const HEX: &[u8; 16] = b"0123456789abcdef";
            hex.push(HEX[(byte >> 4) as usize] as char);
            hex.push(HEX[(byte & 0x0f) as usize] as char);
        }
    }
    hex
}

/// Parse one `Set-Cookie` header value from a youtube.com reply.
///
/// A cookie without `Domain` belongs to `default_host`. Cookies for any domain
/// other than `youtube.com` and its subdomains are dropped. `Max-Age` wins
/// over `Expires`; a deletion (`Max-Age<=0` or a past `Expires`) comes back
/// with an expiry in the past so [`apply_cookie_updates`] removes it.
#[must_use]
pub fn parse_set_cookie_header(
    value: &str,
    default_host: &str,
    now_unix: u64,
) -> Option<WebCookie> {
    let mut fields = value.split(';');
    let (name, cookie_value) = fields.next()?.split_once('=')?;
    let name = name.trim();
    // RFC 6265 §5.2: the value is kept verbatim (quotes included); only the
    // surrounding whitespace goes.
    let cookie_value = cookie_value.trim();
    if name.is_empty() || !name.is_ascii() || name.bytes().any(|b| b <= 0x20 || b == 0x7f) {
        return None;
    }
    if cookie_value.bytes().any(|b| b <= 0x1f || b == 0x7f) {
        return None;
    }
    let mut domain: Option<String> = None;
    let mut path = "/".to_owned();
    let mut secure = false;
    let mut http_only = false;
    let mut max_age: Option<i64> = None;
    let mut expires_at: Option<i64> = None;
    for attr in fields {
        let (key, val) = match attr.split_once('=') {
            Some((key, val)) => (key.trim(), val.trim()),
            None => (attr.trim(), ""),
        };
        match key.to_ascii_lowercase().as_str() {
            "domain" if !val.is_empty() => {
                let host = val
                    .trim_start_matches('.')
                    .trim_end_matches('.')
                    .to_ascii_lowercase();
                if !host.is_empty() {
                    domain = Some(format!(".{host}"));
                }
            }
            "path" if val.starts_with('/') => path = val.to_owned(),
            "secure" => secure = true,
            "httponly" => http_only = true,
            "max-age" => max_age = val.parse::<i64>().ok(),
            "expires" => expires_at = parse_http_date(val),
            _ => {}
        }
    }
    let domain = domain.unwrap_or_else(|| default_host.to_ascii_lowercase());
    if !is_youtube_cookie_domain(&domain) {
        return None;
    }
    let now = i64::try_from(now_unix).unwrap_or(i64::MAX);
    let expires = match (max_age, expires_at) {
        (Some(age), _) if age <= 0 => Some(1),
        (Some(age), _) => Some(now.saturating_add(age)),
        (None, Some(at)) => Some(at.max(1)),
        (None, None) => None,
    };
    Some(WebCookie {
        name: name.to_owned(),
        value: cookie_value.to_owned(),
        domain,
        path,
        secure,
        http_only,
        expires,
    })
}

/// Parse every `Set-Cookie` value of one reply ([`parse_set_cookie_header`]).
#[must_use]
pub fn parse_set_cookie_headers<'a>(
    values: impl IntoIterator<Item = &'a str>,
    default_host: &str,
    now_unix: u64,
) -> Vec<WebCookie> {
    values
        .into_iter()
        .filter_map(|value| parse_set_cookie_header(value, default_host, now_unix))
        .collect()
}

fn cookie_key(cookie: &WebCookie) -> (String, String, String) {
    let path = if cookie.path.is_empty() {
        "/"
    } else {
        cookie.path.as_str()
    };
    (
        cookie
            .domain
            .trim()
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase(),
        path.to_owned(),
        cookie.name.clone(),
    )
}

/// Write `Set-Cookie` updates into a cookie jar: a cookie with the same
/// domain, path and name is replaced, a new one is added, and an update that
/// has already expired deletes its cookie. A jar can hold the same cookie
/// twice (`youtube.com` and `.youtube.com` from a browser export): a deletion
/// removes every copy and a replacement keeps exactly one. Returns whether
/// the jar changed.
pub fn apply_cookie_updates(
    jar: &mut Vec<WebCookie>,
    updates: &[WebCookie],
    now_unix: u64,
) -> bool {
    let now = i64::try_from(now_unix).unwrap_or(i64::MAX);
    let mut keys: Vec<(String, String, String)> = jar.iter().map(cookie_key).collect();
    let mut removed = vec![false; jar.len()];
    let mut changed = false;
    for update in updates {
        let key = cookie_key(update);
        let deleted = update.expires.is_some_and(|at| at > 0 && at <= now);
        let matches: Vec<usize> = (0..jar.len())
            .filter(|&i| !removed[i] && keys[i] == key)
            .collect();
        if deleted {
            for i in matches {
                removed[i] = true;
                changed = true;
            }
            continue;
        }
        match matches.split_first() {
            Some((&first, rest)) => {
                if jar[first] != *update {
                    jar[first] = update.clone();
                    changed = true;
                }
                for &i in rest {
                    removed[i] = true;
                    changed = true;
                }
            }
            None => {
                jar.push(update.clone());
                keys.push(key);
                removed.push(false);
                changed = true;
            }
        }
    }
    let mut position = 0;
    jar.retain(|_| {
        let keep = !removed[position];
        position += 1;
        keep
    });
    changed
}

/// Parse an RFC 7231 / RFC 6265 cookie date (`Wed, 21 Oct 2015 07:28:00 GMT`
/// or the `21-Oct-2015` variant Google sends) into Unix seconds.
fn parse_http_date(value: &str) -> Option<i64> {
    let rest = value.split_once(',').map_or(value, |(_, rest)| rest);
    let tokens: Vec<&str> = rest
        .split([' ', '-'])
        .filter(|token| !token.is_empty())
        .collect();
    let [day, month, year, time, ..] = tokens.as_slice() else {
        return None;
    };
    let day: u32 = day.parse().ok()?;
    let month = match month.to_ascii_lowercase().as_str() {
        "jan" => 1,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    if !year.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut year: i64 = year.parse().ok()?;
    if year < 100 {
        year += if year < 70 { 2000 } else { 1900 };
    }
    // RFC 6265 §5.1.1 refuses years before 1601; past 9999 is not a date.
    if !(1601..=9999).contains(&year) {
        return None;
    }
    let mut clock = time.split(':').map(|field| {
        field
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| field.parse::<u32>().ok())
            .flatten()
    });
    let (Some(Some(hour)), Some(Some(minute)), Some(Some(second)), None) =
        (clock.next(), clock.next(), clock.next(), clock.next())
    else {
        return None;
    };
    if !(1..=31).contains(&day) || hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    days_from_civil(year, month, day)
        .checked_mul(86_400)?
        .checked_add(i64::from(hour * 3_600 + minute * 60 + second))
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_and_sapisidhash_match_rfc3174_and_yt_dlp_format() {
        // RFC 3174 / FIPS 180-4 test vectors.
        assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
        assert_eq!(
            sha1_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
        );

        let cookies = vec![
            WebCookie {
                name: "SAPISID".to_owned(),
                value: "sap_val".to_owned(),
                domain: ".youtube.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: false,
                expires: None,
            },
            WebCookie {
                name: "__Secure-1PAPISID".to_owned(),
                value: "p1_val".to_owned(),
                domain: ".youtube.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: false,
                expires: Some(2_000_000_000),
            },
            WebCookie {
                name: "__Secure-3PAPISID".to_owned(),
                value: "p3_val".to_owned(),
                domain: ".youtube.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: false,
                expires: Some(2_000_000_000),
            },
            // Google-domain or expired cookies must stay excluded from youtube.com headers.
            WebCookie {
                name: "SID".to_owned(),
                value: "google_only".to_owned(),
                domain: ".google.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: true,
                expires: None,
            },
            WebCookie {
                name: "EXPIRED".to_owned(),
                value: "old".to_owned(),
                domain: ".youtube.com".to_owned(),
                path: "/".to_owned(),
                secure: true,
                http_only: false,
                expires: Some(1_000_000_000),
            },
        ];
        let ts = 1_700_000_000u64;
        let filtered = filter_youtube_cookies(&cookies, ts);
        assert_eq!(filtered.len(), 3);
        let cookie_hdr = format_cookie_header(&filtered);
        assert!(!cookie_hdr.contains("google_only"));
        assert!(!cookie_hdr.contains("EXPIRED"));

        let auth = build_sapisidhash(&filtered, ts).unwrap();
        let expected = format!(
            "SAPISIDHASH {ts}_{} SAPISID1PHASH {ts}_{} SAPISID3PHASH {ts}_{}",
            sha1_hex(format!("{ts} sap_val {YOUTUBE_ORIGIN}").as_bytes()),
            sha1_hex(format!("{ts} p1_val {YOUTUBE_ORIGIN}").as_bytes()),
            sha1_hex(format!("{ts} p3_val {YOUTUBE_ORIGIN}").as_bytes()),
        );
        assert_eq!(auth, expected);
    }

    fn jar_cookie(name: &str, value: &str, expires: Option<i64>) -> WebCookie {
        WebCookie {
            name: name.to_owned(),
            value: value.to_owned(),
            domain: ".youtube.com".to_owned(),
            path: "/".to_owned(),
            secure: true,
            http_only: true,
            expires,
        }
    }

    #[test]
    fn set_cookie_rotation_updates_youtube_cookies_and_drops_foreign_domains() {
        let now = 1_766_000_000u64;
        let updates = parse_set_cookie_headers(
            [
                "__Secure-1PSIDTS=sidts-new; Domain=.youtube.com; Path=/; Expires=Sat, 18-Dec-2027 10:00:00 GMT; Secure; HttpOnly; SameSite=lax",
                "VISITOR_INFO1_LIVE=visitor; Max-Age=600; Secure",
                "LOGIN_INFO=; Domain=.youtube.com; Path=/; Expires=Thu, 01-Jan-1970 00:00:10 GMT; Secure",
                "SID=google; Domain=.google.com; Path=/; Secure",
                "not a cookie",
            ],
            YOUTUBE_WEB_HOST,
            now,
        );
        assert_eq!(updates.len(), 3);
        assert_eq!(updates[0].name, "__Secure-1PSIDTS");
        assert_eq!(updates[0].value, "sidts-new");
        assert_eq!(updates[0].domain, ".youtube.com");
        assert!(updates[0].secure && updates[0].http_only);
        assert_eq!(updates[0].expires, Some(1_829_124_000));
        assert_eq!(updates[1].domain, "www.youtube.com");
        assert_eq!(updates[1].expires, Some(now as i64 + 600));
        assert_eq!(updates[2].expires, Some(10));

        let mut jar = vec![
            jar_cookie("__Secure-1PSIDTS", "sidts-old", Some(1_800_000_000)),
            jar_cookie("LOGIN_INFO", "login", Some(1_800_000_000)),
            jar_cookie("SAPISID", "sap", Some(1_800_000_000)),
        ];
        assert!(apply_cookie_updates(&mut jar, &updates, now));
        let names: Vec<(&str, &str)> = jar
            .iter()
            .map(|c| (c.name.as_str(), c.value.as_str()))
            .collect();
        assert_eq!(
            names,
            vec![
                ("__Secure-1PSIDTS", "sidts-new"),
                ("SAPISID", "sap"),
                ("VISITOR_INFO1_LIVE", "visitor"),
            ]
        );
        assert!(!apply_cookie_updates(&mut jar, &updates, now));
    }

    #[test]
    fn http_dates_parse_both_cookie_spellings() {
        assert_eq!(
            parse_http_date("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(
            parse_http_date("Wed, 21-Oct-2015 07:28:00 GMT"),
            Some(1_445_412_480)
        );
        assert_eq!(parse_http_date("Thu, 01-Jan-1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_http_date("garbage"), None);
    }

    #[test]
    fn http_dates_refuse_signed_clock_fields_and_years_out_of_range() {
        assert_eq!(parse_http_date("Wed, 21 Oct 2015 07:+28:00 GMT"), None);
        assert_eq!(parse_http_date("Wed, 21 Oct 2015 +7:28:00 GMT"), None);
        assert_eq!(parse_http_date("Wed, 21 Oct 2015 07:28:00:01 GMT"), None);
        assert_eq!(parse_http_date("Wed, 21 Oct +2015 07:28:00 GMT"), None);
        // Large enough to overflow `days * 86_400` before the range check.
        assert_eq!(
            parse_http_date("Wed, 21 Oct 99999999999999 07:28:00 GMT"),
            None
        );
        assert_eq!(parse_http_date("Wed, 21 Oct 1600 07:28:00 GMT"), None);
        assert_eq!(
            parse_http_date("Fri, 31 Dec 9999 23:59:59 GMT"),
            Some(253_402_300_799)
        );
    }

    #[test]
    fn set_cookie_values_stay_verbatim_and_control_characters_are_refused() {
        let now = 1_766_000_000u64;
        let quoted = parse_set_cookie_header(
            "PREF=\"f6=40000000\"; Domain=.youtube.com; Path=/; Secure",
            YOUTUBE_WEB_HOST,
            now,
        )
        .unwrap();
        assert_eq!(quoted.value, "\"f6=40000000\"");
        for header in [
            "SIDCC=abc\rdef; Domain=.youtube.com",
            "SIDCC=abc\ndef; Domain=.youtube.com",
            "SIDCC=abc\tdef; Domain=.youtube.com",
            "SIDCC=abc\u{7f}; Domain=.youtube.com",
        ] {
            assert_eq!(
                parse_set_cookie_header(header, YOUTUBE_WEB_HOST, now),
                None,
                "{header:?}"
            );
        }
        let dotted = parse_set_cookie_header(
            "SIDCC=v; Domain=YouTube.com.; Path=/; Secure",
            YOUTUBE_WEB_HOST,
            now,
        )
        .unwrap();
        assert_eq!(dotted.domain, ".youtube.com");
        let bare_dot =
            parse_set_cookie_header("SIDCC=v; Domain=.; Secure", YOUTUBE_WEB_HOST, now).unwrap();
        assert_eq!(
            bare_dot.domain, YOUTUBE_WEB_HOST,
            "an empty Domain is absent"
        );
    }

    #[test]
    fn cookie_updates_reach_every_duplicate_and_treat_an_empty_path_as_root() {
        let now = 1_766_000_000u64;
        let host_only = |name: &str, value: &str| WebCookie {
            domain: "youtube.com".to_owned(),
            ..jar_cookie(name, value, Some(1_800_000_000))
        };
        let mut jar = vec![
            jar_cookie("LOGIN_INFO", "login-a", Some(1_800_000_000)),
            host_only("LOGIN_INFO", "login-b"),
            jar_cookie("SIDCC", "sidcc-a", Some(1_800_000_000)),
            host_only("SIDCC", "sidcc-b"),
            WebCookie {
                path: String::new(),
                ..jar_cookie("SAPISID", "sap", Some(1_800_000_000))
            },
        ];
        let updates = [
            jar_cookie("LOGIN_INFO", "", Some(10)),
            jar_cookie("SIDCC", "sidcc-new", Some(1_900_000_000)),
            jar_cookie("SAPISID", "sap-new", Some(1_900_000_000)),
        ];
        assert!(apply_cookie_updates(&mut jar, &updates, now));
        let names: Vec<(&str, &str)> = jar
            .iter()
            .map(|c| (c.name.as_str(), c.value.as_str()))
            .collect();
        assert_eq!(names, vec![("SIDCC", "sidcc-new"), ("SAPISID", "sap-new")]);
        assert!(!apply_cookie_updates(&mut jar, &updates, now));
    }
}
