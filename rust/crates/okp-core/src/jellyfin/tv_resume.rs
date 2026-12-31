//! Resolve the first Apple TV open requested by a phone against the file that will play.
use super::{Failure, Server, direct, in_turn, viewing::uuid};
use serde::Deserialize;
use serde_json::Value;
use std::time::Duration;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PhoneResume {
    position: Option<f64>,
    edition: Option<String>,
}

const LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);

#[cfg(test)]
thread_local! {
    pub(super) static LOOKUP_TIMEOUT_OVERRIDE: std::cell::Cell<Duration> =
        const { std::cell::Cell::new(LOOKUP_TIMEOUT) };
}

impl PhoneResume {
    pub(super) fn resolve(
        &self,
        server: &Server,
        item: Uuid,
        source: &Value,
        multiple: bool,
    ) -> Result<f64, Failure> {
        let edition = direct::file_source_id(source).ok_or(Failure::NoDirectPlay)?;
        let path = format!("/UserItems/{}/UserData", item.simple());
        let matches_phone = self.edition.as_deref() == Some(edition);
        // A cached place tagged with a different edition is evidence that item-wide data may
        // still belong to that edition, even if the server now lists only one file.
        let unambiguous = !multiple && (self.edition.is_none() || matches_phone);
        #[cfg(not(test))]
        let timeout = LOOKUP_TIMEOUT;
        #[cfg(test)]
        let timeout = LOOKUP_TIMEOUT_OVERRIDE.get();
        match in_turn(timeout, || server.get(&path, &[])) {
            Ok(data) => Ok(server_position(&data, item, edition, unambiguous)),
            Err(error @ (Failure::Expired | Failure::AccountClosed)) => Err(error),
            Err(Failure::Denied) => Ok(0.0),
            Err(_) if matches_phone || unambiguous => Ok(self
                .position
                .filter(|n| n.is_finite() && *n > 0.0)
                .unwrap_or(0.0)),
            Err(_) => Ok(0.0),
        }
    }
}

/// Bind a cached position only to an explicit source or to the only file in the same snapshot.
pub(super) fn listed_edition(row: &Value) -> Option<&str> {
    let tag = &row["UserData"]["MediaSourceId"];
    if !tag.is_null() {
        return tag.as_str().filter(|id| direct::valid_media_source_id(id));
    }
    if row["MediaSourceCount"].as_u64().is_some_and(|n| n != 1) {
        return None;
    }
    let [source] = row["MediaSources"].as_array()?.as_slice() else {
        return None;
    };
    direct::file_source_id(source)
}

fn server_position(data: &Value, item: Uuid, edition: &str, unambiguous: bool) -> f64 {
    // Stock Jellyfin UserData is item-wide. Only a single edition can use an untagged position.
    let tag = &data["MediaSourceId"];
    let same_edition = tag.as_str() == Some(edition) || (tag.is_null() && unambiguous);
    if uuid(data, "ItemId") != Some(item) || !same_edition || data["Played"] == true {
        return 0.0;
    }
    data["PlaybackPositionTicks"].as_u64().unwrap_or(0) as f64 / 10_000_000.0
}
