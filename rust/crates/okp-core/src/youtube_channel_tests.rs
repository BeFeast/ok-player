use super::*;
use serde_json::json;

/// A web page of a viewer, with the settings among its other scripts.
pub(crate) fn web_page(settings: &Value) -> String {
    format!(
        "<html><title>ytcfg.set(</title><script>var ytcfg={{set:function(){{}}}};\
         ytcfg.set({{'NOT': 'json'}});ytcfg.set({settings});window.x=1;</script>\
         <script>ytcfg.set({{\"SBOX_SETTINGS\":{{\"LOGGED_IN\":false}}}});\
         var ytInitialData = {{\"title\":\"\\\"DELEGATED_SESSION_ID\\\":\\\"999\\\"\"}};</script></html>"
    )
}

fn read(settings: Value) -> Option<(u32, Option<String>)> {
    AccountChannel::from_page(&web_page(&settings))
        .map(|channel| (channel.auth_user(), channel.page_id().map(str::to_owned)))
}

#[test]
fn the_page_says_which_channel_is_active() {
    let brand = Some("100000000000000000001".to_owned());
    assert_eq!(
        read(json!({"LOGGED_IN": true, "SESSION_INDEX": "0",
                    "DELEGATED_SESSION_ID": "100000000000000000001"})),
        Some((0, brand.clone()))
    );
    assert_eq!(
        read(json!({"LOGGED_IN": true, "SESSION_INDEX": 2,
                    "DATASYNC_ID": "100000000000000000001||200000000000000000002"})),
        Some((2, brand))
    );
    // The personal channel is an answer too.
    for named in [Value::Null, "".into()] {
        assert_eq!(
            read(
                json!({"LOGGED_IN": true, "SESSION_INDEX": "1", "DELEGATED_SESSION_ID": named,
                       "DATASYNC_ID": "200000000000000000002||"})
            ),
            Some((1, None))
        );
    }
}

#[test]
fn a_page_that_does_not_say_is_not_the_personal_channel() {
    for settings in [
        json!({}),
        json!({"DELEGATED_SESSION_ID": "100000000000000000001"}),
        json!({"LOGGED_IN": false, "DELEGATED_SESSION_ID": "100000000000000000001"}),
        json!({"LOGGED_IN": true, "SESSION_INDEX": "1"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "200000000000000000002"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "||"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "100000001||200000002||300000003"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "100000001||200000002||"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "100000001||||"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "100000001|||"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "100000001|200000002||"}),
        json!({"LOGGED_IN": true, "DATASYNC_ID": "||200000000000000000002"}),
        json!({"LOGGED_IN": true, "SESSION_INDEX": "first", "DATASYNC_ID": "200000000000000000002||"}),
        json!({"LOGGED_IN": true, "DELEGATED_SESSION_ID": 7}),
        json!({"LOGGED_IN": true, "DELEGATED_SESSION_ID": "1\r\nX-Other: 1"}),
    ] {
        assert_eq!(read(settings.clone()), None, "{settings}");
    }
    assert_eq!(
        AccountChannel::from_page("ytcfg.set({\"LOGGED_IN\":true"),
        None
    );
}

#[test]
fn a_kept_channel_reads_back_and_a_damaged_one_counts_as_none() {
    let channel = AccountChannel::new(1, Some("100000000000000000001".into()));
    let text = channel.to_text();
    assert_eq!(AccountChannel::parse(&text), Some(channel.clone()));
    let personal = AccountChannel::new(0, None);
    assert_eq!(AccountChannel::parse(&personal.to_text()), Some(personal));
    for damaged in [
        "",
        "1",
        "2.0..abc",
        "1.0.12a.abc",
        "1.0.12\n.abc",
        "1.x.12.abc",
        "1.0.12.",
        "1.0.12.a?",
        "1.0.12.abc.d",
    ] {
        assert_eq!(AccountChannel::parse(damaged), None, "{damaged:?}");
    }
    // Neither a log line nor what is written next to the lists has the id.
    assert!(!format!("{channel:?}").contains("1000"));
    assert!(!channel.lists().contains("100000000000000000001"));
}

#[test]
fn the_mark_of_a_sign_in_fits_only_that_sign_in_and_shows_nothing_of_it() {
    let cookie = |name: &str, value: &str| WebCookie {
        name: name.into(),
        value: value.into(),
        domain: ".youtube.com".into(),
        path: "/".into(),
        secure: true,
        http_only: true,
        expires: None,
    };
    let jar = |login: &str, other: &str| {
        vec![
            cookie("SAPISID", "secret-one"),
            cookie("LOGIN_INFO", login),
            cookie("SIDCC", other),
        ]
    };
    let one = AccountChannel::new(0, Some("100000000000000000001".into()));
    let two = AccountChannel::new(0, Some("100000000000000000002".into()));
    let unknown = lists_mark("", &jar("first", "1"), None);
    assert!(unknown.ends_with(UNKNOWN_CHANNEL));
    assert!(is_mark_of(&unknown, &jar("first", "2")));
    let known = lists_mark(&unknown, &jar("first", "2"), Some(&one));
    assert_ne!(known, unknown);
    assert!(is_mark_of(&known, &jar("first", "1")));
    // The channel counts, and not the random name it was given in this run.
    let again = AccountChannel::new(0, Some("100000000000000000001".into()));
    assert_eq!(lists_mark(&known, &jar("first", "3"), Some(&again)), known);
    assert_ne!(lists_mark(&known, &jar("first", "3"), Some(&two)), known);
    assert!(!is_mark_of(&known, &jar("second", "1")));
    assert!(!is_mark_of("", &[]));
    for hidden in ["secret", "first", "100000000000000000001"] {
        assert!(!known.contains(hidden));
    }
    assert_ne!(unknown, lists_mark("", &jar("first", "1"), None));
}
