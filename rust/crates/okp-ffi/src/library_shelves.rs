use okp_core::library_shelves::{LibraryShelf, albums, films, new_titles, overview, shows};
use serde::Deserialize;
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char};
use std::ptr;

#[derive(Deserialize)]
#[serde(tag = "page", rename_all = "lowercase")]
enum Page {
    Overview {
        continuing: Vec<Value>,
        fresh: Vec<Value>,
        now: u64,
    },
    Films {
        entries: Vec<Value>,
        continuing: Vec<Value>,
    },
    Shows {
        entries: Vec<Value>,
        continuing: Vec<Value>,
        next: Vec<Value>,
    },
    Albums {
        entries: Vec<Value>,
    },
}

#[derive(Deserialize)]
struct Request {
    #[serde(flatten)]
    page: Page,
    private: bool,
}

/// A row as the shell finds it again among its own: its ID, and what the shelf says of it.
fn told(shelf: LibraryShelf) -> Value {
    let rows = shelf.rows.iter().map(|row| {
        let mut told = json!({"id":row["id"]});
        for key in ["why", "name", "parts"] {
            if !row[key].is_null() {
                told[key] = row[key].clone();
            }
        }
        told
    });
    json!({"title":shelf.title,"library":shelf.library,"leads":shelf.leads,
        "rows":rows.collect::<Vec<_>>()})
}

/// The shelves of a page of the connected library: see `okp_core::library_shelves`.
/// Input: `page` is `overview` (with `continuing`, `fresh`, `now` in seconds), `films` (`entries`,
/// `continuing`), `shows` (`entries`, `continuing`, `next`) or `albums` (`entries`), and `private`.
/// The rows are those of the replies of `okp_jellyfin_request`, or the same fields of them.
/// Returns a JSON array of `{title, library, leads, rows:[{id, why, name, parts}]}`, or null for
/// invalid input. Asks nobody. Release a non-null response with `okp_string_free`.
///
/// # Safety
/// `json` must be null or point to a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_library_shelves(json: *const c_char) -> *mut c_char {
    if json.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(json) }.to_bytes();
    let Ok(Request { page, private }) = serde_json::from_slice(bytes) else {
        return ptr::null_mut();
    };
    let shelves = match page {
        Page::Overview {
            continuing,
            fresh,
            now,
        } => overview(&continuing, &fresh, private, now),
        Page::Films {
            entries,
            continuing,
        } => films(&entries, &continuing, private),
        Page::Shows {
            entries,
            continuing,
            next,
        } => shows(&entries, &continuing, &next, private),
        Page::Albums { entries } => albums(&entries),
    };
    let shelves: Value = shelves.into_iter().map(told).collect();
    CString::new(shelves.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

#[derive(Deserialize)]
struct Arrivals {
    fresh: Vec<Value>,
    private: bool,
    now: u64,
}

/// How many titles are new in each library: `{"<library id>":3}`, without those that have none.
/// Input: `fresh`, `private` and `now` as for the overview of `okp_library_shelves`. Null for
/// invalid input. Asks nobody. Release a non-null response with `okp_string_free`.
///
/// # Safety
/// `json` must be null or point to a valid NUL-terminated string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn okp_library_new_titles(json: *const c_char) -> *mut c_char {
    if json.is_null() {
        return ptr::null_mut();
    }
    let bytes = unsafe { CStr::from_ptr(json) }.to_bytes();
    let Ok(asked) = serde_json::from_slice::<Arrivals>(bytes) else {
        return ptr::null_mut();
    };
    let counts = json!(new_titles(&asked.fresh, asked.private, asked.now));
    CString::new(counts.to_string()).map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shelf_names_its_rows_and_why_they_are_there() {
        let input = cr#"{"page":"films","private":false,"continuing":[],"entries":[
            {"id":"a","folder":false,"kind":"Movie","video":{"id":"a","kind":"Movie","duration":6000,"position":0}},
            {"id":"b","folder":false,"kind":"Movie","video":{"id":"b","kind":"Movie","duration":6000,"position":3000}}]}"#;
        let reply = unsafe { okp_library_shelves(input.as_ptr()) };
        assert!(!reply.is_null());
        let shelves: Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(reply) }.to_bytes()).unwrap();
        unsafe { crate::okp_string_free(reply) };
        assert_eq!(shelves[0]["title"], "Finish what you started");
        assert_eq!(shelves[0]["rows"][0], json!({"id":"b","why":"50 min left"}));
        assert_eq!(shelves[1]["rows"][0]["id"], "a");
        assert!(unsafe { okp_library_shelves(c"{}".as_ptr()) }.is_null());
        assert!(unsafe { okp_library_shelves(ptr::null()) }.is_null());
    }

    #[test]
    fn the_list_of_libraries_gets_a_number_for_what_is_new() {
        let input = cr#"{"private":false,"now":1000000,"fresh":[
            {"id":"a","kind":"Movie","library":"m","shelf":"films","added":999999},
            {"id":"b","kind":"Movie","library":"m","shelf":"films","added":999998,"played":true}]}"#;
        let reply = unsafe { okp_library_new_titles(input.as_ptr()) };
        assert!(!reply.is_null());
        let counts: Value =
            serde_json::from_slice(unsafe { CStr::from_ptr(reply) }.to_bytes()).unwrap();
        unsafe { crate::okp_string_free(reply) };
        assert_eq!(counts, json!({"m":1}));
        assert!(unsafe { okp_library_new_titles(c"[]".as_ptr()) }.is_null());
    }
}
