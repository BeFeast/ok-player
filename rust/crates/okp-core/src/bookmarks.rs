//! Pure add/remove/rename/sort/dedup logic for the user's per-file position bookmarks —
//! the marks a viewer drops at the current playhead to jump back to later. Port of the
//! `AddBookmark`/`RemoveBookmark` mutators in `src/OkPlayer.Core/HistoryService.cs`; the
//! `Bookmarks_AddDedupeRemove` case in `tests/OkPlayer.Tests/HistoryServiceTests.cs` is
//! the executable spec. This is list math only over the seconds stored in
//! [`crate::history::FileEntry::bookmarks`] and optional labels in
//! [`crate::history::FileEntry::bookmark_labels`]; where the history document lives and
//! how it is read/written stays behind the shell seam, exactly like [`crate::history`]
//! itself.

use serde::{Deserialize, Serialize};

/// Display title used when a bookmark has no user-assigned label.
pub const DEFAULT_BOOKMARK_TITLE: &str = "Bookmark";

/// An optional user-assigned label for a bookmark timestamp.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BookmarkLabel {
    pub time: f64,
    pub title: String,
}

/// A new bookmark within this many seconds of an existing one is treated as the same
/// spot and refused, so a double-tap at one position does not stack two marks. Mirrors
/// C# `HistoryService.AddBookmark`'s `Math.Abs(existing - time) < 0.5` guard.
pub const ADD_DEDUPE_EPSILON: f64 = 0.5;

/// Tolerance for locating the bookmark to remove — the stored value plus a hair of
/// float slack. Mirrors C# `HistoryService.RemoveBookmark`'s `Math.Abs(existing - time)
/// < 0.01`.
pub const REMOVE_MATCH_EPSILON: f64 = 0.01;

/// Insert `time` as a bookmark, keeping the list sorted and free of near-duplicates.
/// Returns `true` when it was added, `false` when a bookmark already sits within
/// [`ADD_DEDUPE_EPSILON`] or `time` is not a usable position. Non-finite or negative
/// times are rejected: the shell only ever bookmarks a real playhead, but guarding here
/// keeps the "sorted, finite, no near-duplicates" invariant local to this module.
pub fn add(bookmarks: &mut Vec<f64>, time: f64) -> bool {
    if !time.is_finite() || time < 0.0 {
        return false;
    }
    if bookmarks
        .iter()
        .any(|existing| (existing - time).abs() < ADD_DEDUPE_EPSILON)
    {
        return false;
    }

    bookmarks.push(time);
    bookmarks.sort_by(f64::total_cmp);
    true
}

/// Remove every bookmark within [`REMOVE_MATCH_EPSILON`] of `time`. Returns `true` when
/// at least one mark was dropped. Matching a small window (rather than exact equality)
/// lets a row built from a formatted/rounded timestamp still find its stored mark.
pub fn remove(bookmarks: &mut Vec<f64>, time: f64) -> bool {
    if !time.is_finite() {
        return false;
    }
    let before = bookmarks.len();
    bookmarks.retain(|existing| (existing - time).abs() >= REMOVE_MATCH_EPSILON);
    bookmarks.len() != before
}

/// Normalize a user-provided bookmark title: collapse control characters and runs of
/// whitespace, returning `None` when empty so callers fall back to
/// [`DEFAULT_BOOKMARK_TITLE`].
pub fn normalize_title(title: &str) -> Option<String> {
    let cleaned = title
        .split_whitespace()
        .map(|part| {
            part.chars()
                .filter(|ch| !ch.is_control())
                .collect::<String>()
        })
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Find the stored bookmark timestamp closest to `time` within [`REMOVE_MATCH_EPSILON`].
pub fn find_time(bookmarks: &[f64], time: f64) -> Option<f64> {
    if !time.is_finite() {
        return None;
    }
    bookmarks
        .iter()
        .copied()
        .filter(|existing| (existing - time).abs() < REMOVE_MATCH_EPSILON)
        .min_by(|a, b| (a - time).abs().total_cmp(&(b - time).abs()))
}

/// Look up the user-assigned label for a bookmark at `time`.
pub fn label_for(labels: &[BookmarkLabel], time: f64) -> Option<&str> {
    if !time.is_finite() {
        return None;
    }
    labels
        .iter()
        .filter(|entry| (entry.time - time).abs() < REMOVE_MATCH_EPSILON)
        .min_by(|a, b| (a.time - time).abs().total_cmp(&(b.time - time).abs()))
        .map(|entry| entry.title.as_str())
        .filter(|title| !title.is_empty())
}

/// Set or clear the user-assigned label for the stored bookmark matching `time`.
/// Returns `true` when the labels list changed, `false` when no bookmark matched or the
/// label was already identical.
pub fn set_label(
    bookmarks: &[f64],
    labels: &mut Vec<BookmarkLabel>,
    time: f64,
    title: &str,
) -> bool {
    let Some(matched_time) = find_time(bookmarks, time) else {
        return false;
    };
    let normalized = normalize_title(title);
    let existing_index = labels
        .iter()
        .position(|entry| (entry.time - matched_time).abs() < REMOVE_MATCH_EPSILON);

    match (existing_index, normalized) {
        (Some(index), Some(clean)) => {
            if labels[index].title == clean {
                return false;
            }
            labels[index].time = matched_time;
            labels[index].title = clean;
            labels.sort_by(|a, b| a.time.total_cmp(&b.time));
            true
        }
        (None, Some(clean)) => {
            labels.push(BookmarkLabel {
                time: matched_time,
                title: clean,
            });
            labels.sort_by(|a, b| a.time.total_cmp(&b.time));
            true
        }
        (Some(_), None) => remove_label(labels, matched_time),
        (None, None) => false,
    }
}

/// Remove every bookmark label within [`REMOVE_MATCH_EPSILON`] of `time`.
pub fn remove_label(labels: &mut Vec<BookmarkLabel>, time: f64) -> bool {
    if !time.is_finite() {
        return false;
    }
    let before = labels.len();
    labels.retain(|entry| (entry.time - time).abs() >= REMOVE_MATCH_EPSILON);
    labels.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_inserts_and_keeps_the_list_sorted() {
        let mut bookmarks = Vec::new();
        assert!(add(&mut bookmarks, 50.0));
        assert!(add(&mut bookmarks, 10.0));
        assert!(add(&mut bookmarks, 30.0));
        assert_eq!(bookmarks, [10.0, 30.0, 50.0]);
    }

    #[test]
    fn add_refuses_a_near_duplicate_within_half_a_second() {
        let mut bookmarks = vec![100.0];
        // 100.2 is inside the 0.5 s window -> refused, list unchanged.
        assert!(!add(&mut bookmarks, 100.2));
        assert!(!add(&mut bookmarks, 99.6));
        assert_eq!(bookmarks, [100.0]);
    }

    #[test]
    fn add_accepts_a_mark_exactly_half_a_second_away() {
        // The guard is strict (`< 0.5`), so a mark 0.5 s away is a distinct spot.
        let mut bookmarks = vec![100.0];
        assert!(add(&mut bookmarks, 100.5));
        assert_eq!(bookmarks, [100.0, 100.5]);
    }

    #[test]
    fn add_rejects_non_finite_and_negative_times() {
        let mut bookmarks = Vec::new();
        assert!(!add(&mut bookmarks, f64::NAN));
        assert!(!add(&mut bookmarks, f64::INFINITY));
        assert!(!add(&mut bookmarks, -1.0));
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn remove_drops_the_matching_mark_and_reports_it() {
        let mut bookmarks = vec![10.0, 100.0];
        // Within 0.01 s of the stored 100.0.
        assert!(remove(&mut bookmarks, 100.005));
        assert_eq!(bookmarks, [10.0]);
    }

    #[test]
    fn remove_returns_false_when_nothing_matches() {
        let mut bookmarks = vec![10.0, 100.0];
        assert!(!remove(&mut bookmarks, 55.0));
        assert_eq!(bookmarks, [10.0, 100.0]);
    }

    // The Windows `Bookmarks_AddDedupeRemove` spec, end to end: add 100, a 100.2 add is
    // deduped to a single mark, then remove empties the list.
    #[test]
    fn add_dedupe_remove_round_trip() {
        let mut bookmarks = Vec::new();
        assert!(add(&mut bookmarks, 100.0));
        assert!(!add(&mut bookmarks, 100.2));
        assert_eq!(bookmarks, [100.0]);
        assert!(remove(&mut bookmarks, 100.0));
        assert!(bookmarks.is_empty());
    }

    #[test]
    fn labels_normalize_set_update_and_clear() {
        let bookmarks = vec![10.0, 42.0];
        let mut labels = Vec::new();

        assert_eq!(
            normalize_title("  Key \n\t scene  "),
            Some("Key scene".to_owned())
        );
        assert_eq!(normalize_title("   \t\r\n "), None);

        assert!(set_label(&bookmarks, &mut labels, 42.004, "  Key scene  "));
        assert_eq!(label_for(&labels, 42.0), Some("Key scene"));
        assert!(!set_label(&bookmarks, &mut labels, 42.0, "Key scene"));

        assert!(set_label(&bookmarks, &mut labels, 10.0, "Opening"));
        assert_eq!(labels[0].time, 10.0);
        assert_eq!(labels[1].time, 42.0);

        assert!(!set_label(&bookmarks, &mut labels, 99.0, "Missing"));
        assert!(set_label(&bookmarks, &mut labels, 42.0, "   "));
        assert_eq!(label_for(&labels, 42.0), None);
        assert!(!set_label(&bookmarks, &mut labels, 42.0, ""));

        assert!(remove_label(&mut labels, 10.005));
        assert!(labels.is_empty());
    }
}
