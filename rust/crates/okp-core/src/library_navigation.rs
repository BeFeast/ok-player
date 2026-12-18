//! Navigation for one profile's visible libraries, in server order.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[derive(Debug, Deserialize)]
pub struct LibraryEntry {
    pub id: String,
    pub title: String,
}

#[derive(Debug, Deserialize)]
pub struct LibraryNavigationRequest {
    pub libraries: Vec<LibraryEntry>,
    pub favorites: Vec<String>,
    pub query: String,
    pub toggle: Option<String>,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct LibraryNavigation<'a> {
    /// All pins for this profile, including those hidden by the current query.
    pub favorites: Vec<&'a str>,
    /// Matching favorites in pin order.
    pub pinned: Vec<&'a str>,
    /// Remaining matches in server order.
    pub others: Vec<&'a str>,
}

/// The first occurrence of a stable ID supplies its title and position.
/// An empty ID cannot identify a library and invalidates the request.
pub fn library_navigation(request: &LibraryNavigationRequest) -> Option<LibraryNavigation<'_>> {
    let query = request.query.trim().to_uppercase();
    let mut available = HashSet::new();
    let mut matching = HashSet::new();
    for library in &request.libraries {
        let id = library.id.as_str();
        if id.trim().is_empty() {
            return None;
        }
        if available.insert(id)
            && (query.is_empty() || library.title.to_uppercase().contains(&query))
        {
            matching.insert(id);
        }
    }

    // Claim each available ID once, independently of the filter.
    let mut favorites: Vec<_> = request
        .favorites
        .iter()
        .map(String::as_str)
        .filter(|id| available.remove(*id))
        .collect();
    if let Some(id) = request.toggle.as_deref() {
        if available.contains(id) {
            favorites.push(id);
        } else {
            favorites.retain(|&pin| pin != id);
        }
    }

    let pinned = favorites
        .iter()
        .copied()
        .filter(|id| matching.remove(*id))
        .collect();
    let others = request
        .libraries
        .iter()
        .map(|library| library.id.as_str())
        .filter(|id| matching.remove(*id))
        .collect();
    Some(LibraryNavigation {
        favorites,
        pinned,
        others,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> LibraryNavigationRequest {
        LibraryNavigationRequest {
            libraries: (1..=20)
                .map(|n| LibraryEntry {
                    id: format!("id-{n}"),
                    title: format!("Library {n}"),
                })
                .collect(),
            favorites: vec!["id-17".into(), "id-3".into()],
            query: String::new(),
            toggle: None,
        }
    }

    #[test]
    fn twentieth_library_can_be_found_pinned_and_returned_to_server_order() {
        let mut req = request();
        req.query = "  RY 20  ".into();
        let result = library_navigation(&req).unwrap();
        assert_eq!(result.favorites, ["id-17", "id-3"]);
        assert!(result.pinned.is_empty());
        assert_eq!(result.others, ["id-20"]);

        req.toggle = Some("id-20".into());
        let result = library_navigation(&req).unwrap();
        assert_eq!(result.favorites, ["id-17", "id-3", "id-20"]);
        assert_eq!(result.pinned, ["id-20"]);
        assert!(result.others.is_empty());

        req.favorites.push("id-20".into());
        req.query = "   ".into();
        let result = library_navigation(&req).unwrap();
        assert_eq!(result.pinned, ["id-17", "id-3"]);
        assert_eq!(result.others.len(), 18);
        assert_eq!(&result.others[..3], &["id-1", "id-2", "id-4"]);
        assert_eq!(&result.others[16..], &["id-19", "id-20"]);
    }

    #[test]
    fn unicode_search_keeps_equal_titles_and_uses_the_first_copy_of_an_id() {
        let mut req = request();
        req.libraries[0].title = "Été à Montréal".into();
        req.libraries[2].title = "Été à Montréal".into();
        req.libraries.push(LibraryEntry {
            id: "id-1".into(),
            title: "Second copy".into(),
        });
        req.query = "\u{3000}ÉTÉ À mOn\u{3000}".into();
        let result = library_navigation(&req).unwrap();
        assert_eq!(result.pinned, ["id-3"]);
        assert_eq!(result.others, ["id-1"]);
        req.query = "Second copy".into();
        let result = library_navigation(&req).unwrap();
        assert!(result.pinned.is_empty() && result.others.is_empty());
        assert_eq!(result.favorites, ["id-17", "id-3"]);
    }

    #[test]
    fn unavailable_libraries_cannot_be_pinned_or_restored_by_stale_preferences() {
        let mut req = request();
        req.favorites
            .extend(["id-3".to_owned(), "removed".to_owned()]);
        req.toggle = Some("removed".into());
        req.libraries.truncate(4);
        let result = library_navigation(&req).unwrap();
        assert_eq!(result.favorites, ["id-3"]);
        assert_eq!(result.pinned, ["id-3"]);
        assert_eq!(result.others, ["id-1", "id-2", "id-4"]);
        req.libraries.clear();
        let result = library_navigation(&req).unwrap();
        assert!(
            result.favorites.is_empty() && result.pinned.is_empty() && result.others.is_empty()
        );
    }
}
