//! YouTube for a phone that plays it itself: what a search finds, and the stretches to jump over.
//! Nobody is signed in, and no library is needed.
use super::catalogue::{youtube_error, youtube_video};
use super::http::ApiError;
use crate::youtube_browse::{BrowseIdentity, YoutubeBrowseClient, is_video_id};
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Question {
    Search {
        text: String,
        cursor: Option<String>,
    },
    /// Where viewers jump over an ad inside this video.
    Jumps { video: String },
}

/// `search` answers as `/v1/search` of `docs/remote-protocol.md` does. `jumps` has a list of
/// `start`, `until` and `target` in seconds. Blocks: call it on a worker.
#[must_use]
pub fn answer_web_video(question: &[u8]) -> Value {
    ask(&YoutubeBrowseClient::default(), question).unwrap_or_else(|error| error.document())
}

fn ask(client: &YoutubeBrowseClient, question: &[u8]) -> Result<Value, ApiError> {
    match serde_json::from_slice(question).map_err(|_| ApiError::bad_request())? {
        Question::Search { text, cursor } => {
            let page = client
                .search_youtube(BrowseIdentity::SignedOut, &text, cursor.as_deref())
                .map_err(youtube_error)?;
            let items: Vec<_> = page
                .videos
                .iter()
                .filter(|video| !video.is_upcoming_premiere && is_video_id(&video.video_id))
                .map(youtube_video)
                .collect();
            Ok(json!({"title":text,"layout":"videos","next":page.continuation,"items":items}))
        }
        Question::Jumps { video } => {
            if !is_video_id(&video) {
                return Err(ApiError::bad_request());
            }
            let address = format!("https://www.youtube.com/watch?v={video}");
            let points = crate::jump_ahead::fetch(&address).unwrap_or_default();
            let jumps: Vec<_> = points
                .iter()
                .map(|p| json!({"start":p.start,"until":p.offer_end,"target":p.target}))
                .collect();
            Ok(json!({"jumps":jumps}))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube_browse::tests as youtube;

    #[test]
    fn a_search_finds_videos_without_an_account_and_a_wrong_question_is_refused() {
        let reply = youtube::http(200, &[], &youtube::search_reply().to_string());
        let site = youtube::Server::start(vec![reply]);
        let client = YoutubeBrowseClient::for_loopback_test(site.origin.clone(), youtube::NOW);
        let page = ask(&client, br#"{"search":{"text":"home lab"}}"#).unwrap();
        let first = &page["items"][0];
        assert_eq!(
            (page["layout"].as_str(), first["source"].as_str()),
            (Some("videos"), Some("youtube"))
        );
        assert!(first["id"].as_str().unwrap().starts_with("youtube.video."));
        for wrong in [
            &b"{}"[..],
            br#"{"jumps":{"video":"../etc"}}"#,
            br#"{"search":{"text":" "}}"#,
        ] {
            assert!(ask(&client, wrong).is_err());
        }
    }
}
