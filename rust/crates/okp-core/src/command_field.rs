//! The command field in the browse top bar: what one line of text means.
//!
//! One field replaces the Search button, the Open URL button and its dialog. Typing searches
//! what the player already knows; a pasted link offers to open it first; opening a file is
//! always one result away. The shells list their own history and library and ask this module
//! only whether the text is a link and which items answer it, in what order, so every
//! platform reads the same text the same way.

use std::ffi::OsStr;

/// The text as a link the player can open, when that is what was pasted or typed: a URL with
/// a network scheme, or an `ok-player:` link. Anything with white space inside is a search.
pub fn link(query: &str) -> Option<&str> {
    let text = query.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    (crate::ok_player_uri::is_link(OsStr::new(text))
        || crate::media_formats::is_playable_url(Some(text)))
    .then_some(text)
}

/// A link as its result row shows it: without the scheme and a leading `www.`, which tell
/// the reader nothing, so the host and what follows it fit the row.
pub fn link_display(link: &str) -> String {
    let rest = link.split_once("://").map_or(link, |(_, rest)| rest);
    rest.strip_prefix("www.")
        .unwrap_or(rest)
        .trim_end_matches('/')
        .to_owned()
}

/// How well `text` answers `query`, lower is better, or `None` when it does not.
///
/// Every word of the query has to appear, in any order and any case. A title that starts
/// with the query ranks first, one where a word starts with it second, a match in the middle
/// of a word last.
pub fn match_rank(query: &str, text: &str) -> Option<u32> {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return None;
    }
    let text = text.to_lowercase();
    if !query.split_whitespace().all(|term| text.contains(term)) {
        return None;
    }
    if text.starts_with(&query) {
        return Some(0);
    }
    let first = query.split_whitespace().next().unwrap_or_default();
    let at_word_start = text
        .split(|c: char| !c.is_alphanumeric())
        .any(|word| !word.is_empty() && word.starts_with(first));
    Some(if at_word_start { 1 } else { 2 })
}

/// The candidates that answer `query`, best first, at most `limit`: their positions in
/// `candidates`. Equal ranks keep the order they came in, which the shells make recency.
pub fn search<'a>(
    query: &str,
    candidates: impl IntoIterator<Item = &'a str>,
    limit: usize,
) -> Vec<usize> {
    let mut ranked = candidates
        .into_iter()
        .enumerate()
        .filter_map(|(index, text)| match_rank(query, text).map(|rank| (rank, index)))
        .collect::<Vec<_>>();
    ranked.sort_by_key(|(rank, index)| (*rank, *index));
    ranked
        .into_iter()
        .take(limit)
        .map(|(_, index)| index)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_is_shown_by_its_host_and_path() {
        assert_eq!(
            link_display("https://www.youtube.com/watch?v=aqz-KE-bpKQ"),
            "youtube.com/watch?v=aqz-KE-bpKQ"
        );
        assert_eq!(link_display("http://example.test/"), "example.test");
        assert_eq!(
            link_display("https://media.example.test/a/b.mkv"),
            "media.example.test/a/b.mkv"
        );
        // A link without a network scheme is shown as it is.
        assert_eq!(
            link_display("ok-player:open?url=https%3A%2F%2Fexample.test"),
            "ok-player:open?url=https%3A%2F%2Fexample.test"
        );
    }

    #[test]
    fn a_pasted_link_is_a_link_and_a_sentence_is_a_search() {
        assert_eq!(
            link("  https://example.test/watch?v=abc  "),
            Some("https://example.test/watch?v=abc")
        );
        assert_eq!(
            link("ok-player:open?url=https%3A%2F%2Fexample.test%2Fa.mp4"),
            Some("ok-player:open?url=https%3A%2F%2Fexample.test%2Fa.mp4")
        );
        assert_eq!(link("https://"), None);
        assert_eq!(link("space odyssey"), None);
        assert_eq!(link("see https://example.test/a.mp4"), None);
        assert_eq!(link("example.test"), None);
        assert_eq!(link(""), None);
        assert_eq!(link("   "), None);
    }

    #[test]
    fn every_word_must_match_and_a_leading_match_ranks_first() {
        assert_eq!(match_rank("space", "Space Odyssey"), Some(0));
        assert_eq!(match_rank("odyssey", "2001: A Space Odyssey"), Some(1));
        assert_eq!(match_rank("dyss", "2001: A Space Odyssey"), Some(2));
        assert_eq!(
            match_rank("ODYSSEY space", "2001: A Space Odyssey"),
            Some(1)
        );
        assert_eq!(match_rank("space opera", "2001: A Space Odyssey"), None);
        assert_eq!(match_rank("", "anything"), None);
        assert_eq!(match_rank("  ", "anything"), None);
        // Not only Latin text.
        assert_eq!(match_rank("рельсы", "Рельсы-рельсы, шпалы-шпалы"), Some(0));
    }

    #[test]
    fn results_come_best_first_and_keep_recency_among_equals() {
        let titles = [
            "Night Harbour",
            "The Harbour at Night",
            "Evening Transit",
            "Harbour Lights",
            "Unharboured",
        ];
        assert_eq!(search("harbour", titles, 10), vec![3, 0, 1, 4]);
        assert_eq!(search("harbour", titles, 2), vec![3, 0]);
        assert_eq!(search("night harbour", titles, 10), vec![0, 1]);
        assert!(search("", titles, 10).is_empty());
        assert!(search("zebra", titles, 10).is_empty());
    }
}
