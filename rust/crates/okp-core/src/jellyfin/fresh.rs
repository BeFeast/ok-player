//! What came to each library in the last weeks. Every library is asked by itself: one list of the
//! newest files of all of them is full of whatever was copied last.

use super::*;

/// Pages of one library. Recordings and seasons come in many files, and a card counts them.
const PAGES: usize = 5;
/// The home videos that are ready to be watched, when the viewer keeps them apart from the others.
const READY: &str = "Published";

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Films,
    Shows,
    Videos,
    Albums,
}

impl Kind {
    fn types(self) -> &'static str {
        match self {
            Self::Films => "Movie",
            Self::Shows => "Episode",
            Self::Videos => "Video,Movie,MusicVideo",
            Self::Albums => "MusicAlbum",
        }
    }

    fn shelf(self) -> &'static str {
        match self {
            Self::Films => "films",
            Self::Shows => "shows",
            Self::Videos => "videos",
            Self::Albums => "albums",
        }
    }
}

struct Library {
    id: Uuid,
    kind: Kind,
}

fn libraries(visibility: &Visibility) -> Vec<Library> {
    let roots: Vec<_> = visibility
        .roots()
        .iter()
        .filter_map(|row| {
            let id = Uuid::parse_str(row["Id"].as_str()?).ok()?;
            let kind = match row["CollectionType"].as_str()? {
                "movies" => Kind::Films,
                "tvshows" => Kind::Shows,
                "homevideos" => Kind::Videos,
                "music" => Kind::Albums,
                _ => return None,
            };
            let name = row["Name"].as_str().unwrap_or_default();
            let ready = kind == Kind::Videos && name.eq_ignore_ascii_case(READY);
            Some((Library { id, kind }, ready))
        })
        .collect();
    let apart = roots.iter().any(|(_, ready)| *ready);
    roots
        .into_iter()
        .filter(|(library, ready)| library.kind != Kind::Videos || !apart || *ready)
        .map(|(library, _)| library)
        .collect()
}

fn added(row: &Value) -> Option<u64> {
    viewing::timestamp(&row["DateCreated"])
}

/// The rows of one library that came after `since`, the newest first.
fn rows(
    server: &Server,
    visibility: &Visibility,
    library: &Library,
    since: u64,
    private: bool,
) -> Result<Vec<Value>, Failure> {
    let parent = library.id.simple().to_string();
    let limit = PAGE_SIZE.to_string();
    let pages = match library.kind {
        Kind::Films | Kind::Albums => 1,
        Kind::Shows | Kind::Videos => PAGES,
    };
    let mut found = Vec::new();
    for page in 0..pages {
        let start = (page * PAGE_SIZE).to_string();
        let reply = server.get(
            "/Items",
            &[
                ("parentId", parent.as_str()),
                ("recursive", "true"),
                ("collapseBoxSetItems", "false"),
                ("includeItemTypes", library.kind.types()),
                ("sortBy", "DateCreated"),
                ("sortOrder", "Descending"),
                ("enableUserData", if private { "false" } else { "true" }),
                ("fields", FRESH_FIELDS),
                ("startIndex", &start),
                ("limit", &limit),
            ],
        )?;
        let listed = reply["Items"].as_array().ok_or(Failure::InvalidReply)?;
        let listed = &listed[..listed.len().min(PAGE_SIZE)];
        let recent: Vec<_> = listed
            .iter()
            .filter(|row| added(row).is_some_and(|date| date >= since))
            .cloned()
            .collect();
        if library.kind == Kind::Shows {
            visibility.prepare_episodes(server, &recent)?;
        } else {
            visibility.prepare(server, &recent)?;
        }
        let all = recent.len() == PAGE_SIZE;
        found.extend(recent);
        if !all {
            break;
        }
    }
    Ok(found)
}

const FRESH_FIELDS: &str =
    "CustomRating,DateCreated,Genres,MediaSourceCount,Overview,ParentId,ProviderIds,Tags";

/// The page for [`Shelf::Fresh`]. A library that does not answer is left out, and `partial` says so;
/// what the others have is shown.
pub(super) fn read(
    server: &Server,
    visibility: &Visibility,
    viewing: &viewing::Viewing,
) -> Result<Listed, Failure> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |time| time.as_secs());
    let since = now.saturating_sub(crate::library_shelves::NEW_FOR_DAYS * 24 * 60 * 60);
    let libraries = libraries(visibility);
    let private = viewing.private;
    let answers: Vec<Result<Vec<Value>, Failure>> = std::thread::scope(|scope| {
        let asked: Vec<_> = libraries
            .iter()
            .map(|library| scope.spawn(move || rows(server, visibility, library, since, private)))
            .collect();
        let answers = asked.into_iter().map(|library| library.join());
        answers
            .map(|answer| answer.unwrap_or(Err(Failure::Unavailable)))
            .collect()
    });
    let (mut items, mut identities) = (Vec::new(), std::collections::HashMap::new());
    let mut partial = false;
    for (library, answer) in libraries.iter().zip(answers) {
        let rows = match answer {
            Ok(rows) => rows,
            Err(error @ (Failure::Expired | Failure::AccountClosed)) => return Err(error),
            Err(_) => {
                partial = true;
                continue;
            }
        };
        for row in rows.iter().filter(|row| visibility.permits(row)) {
            let item = if library.kind == Kind::Albums {
                libraries::album(row)
            } else {
                discover::project_with_identity(row, true, visibility).map(
                    |(mut item, identity)| {
                        viewing.identify_home_item(&mut item, row);
                        if let (Some(identity), Some(id)) = (identity, item["id"].as_str()) {
                            identities.insert(id.to_owned(), identity);
                        }
                        item
                    },
                )
            };
            let Some(mut item) = item else { continue };
            item["library"] = library.id.simple().to_string().into();
            item["shelf"] = library.kind.shelf().into();
            item["added"] = added(row).into();
            items.push(item);
        }
    }
    let mut page = json!({"items":items});
    if partial {
        page["partial"] = true.into();
    }
    viewing.redact(&mut page);
    Ok((page, identities))
}
